//! 进程 DACL（自授权）与 SDDL 解析——让 Frame Server 能核验本生产者的映像名（ADR-014 D4）。
//!
//! 背景（M1-T6 真机取证，run `G1-20261116-155907-4428`）：MediaSource 客户端用
//! `GetNamedPipeServerProcessId` + `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` 核验
//! 管道服务端的映像名（ADR-012 S3）。能否打开取决于**生产者进程的 DACL**：由安装器 /
//! 计划任务 / PowerShell 启动的进程使用令牌默认 DACL（本人、Administrators、SYSTEM），
//! LocalService（Frame Server）被拒 ⇒ 核验只能 fail-open。本模块让生产者在启动时给
//! 自己的进程 DACL 补上「仅 `PROCESS_QUERY_LIMITED_INFORMATION`」的 ACE，授予对象 =
//! 管道 DACL 已授权的客户端身份集合（不新增任何身份）。
//!
//! `unsafe` 纪律与父模块 [`super`] 相同：仅限单个 Win32 调用点，逐调用附 SAFETY 注释。
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::Mutex;

use windows_sys::core::PWSTR;
use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    AclSizeInformation, AddAccessAllowedAceEx, AddAce, EqualSid, FreeSid, GetAce,
    GetAclInformation, GetLengthSid, GetSecurityDescriptorDacl, InitializeAcl, ACCESS_ALLOWED_ACE,
    ACE_HEADER, ACL, ACL_REVISION, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use super::{last_error, FfiError};

/// Win32 `ACCESS_ALLOWED_ACE_TYPE`（值固定为 0x00；windows-sys 把它放在需要额外 feature 的
/// `Win32::System::SystemServices` 模块，这里直接写值）。
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x00;

/// 「读 DACL → 改 → 写回」必须串行：同一进程内并发自授权会互相覆盖（单元测试并行运行）。
static GRANT_LOCK: Mutex<()> = Mutex::new(());

/// 由 LocalFree 释放的安全描述符。
struct OwnedDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for OwnedDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: self.0 来自成功的 GetSecurityInfo / ConvertString…，归属本函数。
            unsafe { LocalFree(self.0) };
        }
    }
}

/// 由 FreeSid 释放的 SID。
struct OwnedSid(PSID);

impl Drop for OwnedSid {
    fn drop(&mut self) {
        // SAFETY: self.0 来自成功的 ConvertStringSidToSidW，归属本函数。
        unsafe { FreeSid(self.0) };
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn sid_from_string(sid: &str) -> Result<OwnedSid, FfiError> {
    let wide = to_wide(sid);
    let mut out: PSID = std::ptr::null_mut();
    // SAFETY: wide 为 NUL 结尾宽字符串；out 收到的 SID 归属本函数（OwnedSid 释放）。
    if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut out) } == 0 {
        return Err(last_error("ConvertStringSidToSidW"));
    }
    Ok(OwnedSid(out))
}

fn sid_to_string(sid: PSID) -> Result<String, FfiError> {
    let mut ptr: PWSTR = std::ptr::null_mut();
    // SAFETY: sid 为合法 SID；ptr 收到的字符串归属本函数（LocalFree 释放）。
    if unsafe { ConvertSidToStringSidW(sid, &mut ptr) } == 0 {
        return Err(last_error("ConvertSidToStringSidW"));
    }
    let mut len = 0usize;
    // SAFETY: ptr 指向 NUL 结尾字符串。
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: 前 len 个 UTF-16 单元刚被验证可读。
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) });
    // SAFETY: ptr 来自成功的 ConvertSidToStringSidW，归属本函数。
    unsafe { LocalFree(ptr.cast()) };
    Ok(s)
}

/// 当前进程的 DACL 指针（生存期由返回的描述符持有；指针为空 = 进程没有 DACL = 不设限）。
fn process_dacl() -> Result<(*mut ACL, OwnedDescriptor), FfiError> {
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess 返回恒有效的伪句柄；各输出指针均为本函数的有效变量。
    let rc = unsafe {
        GetSecurityInfo(
            GetCurrentProcess(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(FfiError {
            op: "GetSecurityInfo",
            code: rc,
        });
    }
    Ok((dacl, OwnedDescriptor(sd)))
}

fn acl_info(acl: *mut ACL) -> Result<ACL_SIZE_INFORMATION, FfiError> {
    let mut info: ACL_SIZE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: acl 为有效 ACL；info 为正确大小的输出缓冲。
    if unsafe {
        GetAclInformation(
            acl,
            &mut info as *mut ACL_SIZE_INFORMATION as *mut c_void,
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(last_error("GetAclInformation"));
    }
    Ok(info)
}

/// 第 `index` 条 ACE：其头部指针与总长度（字节数）。
fn acl_ace(acl: *mut ACL, index: u32) -> Result<(*const ACE_HEADER, u32), FfiError> {
    let mut ace: *mut c_void = std::ptr::null_mut();
    // SAFETY: index < AceCount（调用方保证）；ace 接收 ACL 内部指针（生存期随 ACL）。
    if unsafe { GetAce(acl, index, &mut ace) } == 0 {
        return Err(last_error("GetAce"));
    }
    // SAFETY: GetAce 返回的指针指向一条完整的 ACE，其首部即 ACE_HEADER。
    let header = unsafe { &*ace.cast::<ACE_HEADER>() };
    Ok((header, u32::from(header.AceSize)))
}

/// allow-ACE 内嵌的 SID 指针。
fn allow_ace_sid(header: *const ACE_HEADER) -> PSID {
    // SAFETY: 调用方已确认 AceType == ACCESS_ALLOWED_ACE_TYPE；SidStart 是 ACE 内的合法 SID。
    unsafe {
        let ace = &*header.cast::<ACCESS_ALLOWED_ACE>();
        std::ptr::addr_of!(ace.SidStart).cast_mut().cast::<c_void>()
    }
}

/// 该 ACL 中授予 `sid`、且掩码完整包含 `mask` 的 allow-ACE 条数。
fn count_grants(dacl: *mut ACL, sid: PSID, mask: u32) -> Result<usize, FfiError> {
    let mut hits = 0usize;
    for index in 0..acl_info(dacl)?.AceCount {
        let (header, _) = acl_ace(dacl, index)?;
        // SAFETY: header 来自 GetAce，指向一条完整的 ACE。
        if unsafe { (*header).AceType } != ACCESS_ALLOWED_ACE_TYPE {
            continue;
        }
        // SAFETY: 两个 SID 指针均有效（ACE 内嵌 SID 与调用方解析出的 SID）。
        let same = unsafe { EqualSid(allow_ace_sid(header), sid) } != 0;
        // SAFETY: allow-ACE，掩码字段紧随头部。
        let ace_mask = unsafe { (*header.cast::<ACCESS_ALLOWED_ACE>()).Mask };
        if same && ace_mask & mask == mask {
            hits += 1;
        }
    }
    Ok(hits)
}

/// 进程 DACL 中授予 `sid`、且掩码**完整包含** `mask` 的 allow-ACE 条数。
///
/// 与 [`grant_process_query_access`] 串行：读取期间若有并发写回，`GetSecurityInfo` 会以
/// `ERROR_INSUFFICIENT_BUFFER`（122）失败（DACL 在其内部拷贝时变大——2026-11-24
/// 压力测试 6/6 复现）。
///
/// # Errors
/// SID 字符串非法 / `GetSecurityInfo` 等系统调用失败。
pub fn process_dacl_grant_count(sid: &str, mask: u32) -> Result<usize, FfiError> {
    let _guard = GRANT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let want = sid_from_string(sid)?;
    let (dacl, _sd) = process_dacl()?;
    if dacl.is_null() {
        return Ok(0); // 没有 DACL = 不设限，没有 ACE 可数
    }
    count_grants(dacl, want.0, mask)
}

/// SDDL 中所有 allow-ACE 的 SID 字符串（缩写已展开：`LS` → `S-1-5-19` 等），按首次出现顺序。
///
/// # Errors
/// SDDL 非法。
pub fn sddl_allow_sids(sddl: &str) -> Result<Vec<String>, FfiError> {
    let wide = to_wide(sddl);
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: wide 为 NUL 结尾宽字符串；sd 收到的描述符归属本函数（OwnedDescriptor 释放）。
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(last_error("ConvertStringSecurityDescriptor"));
    }
    let _owned = OwnedDescriptor(sd);
    let mut present: i32 = 0;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut defaulted: i32 = 0;
    // SAFETY: sd 为有效描述符；三个输出均为本函数的有效变量。
    if unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) } == 0 {
        return Err(last_error("GetSecurityDescriptorDacl"));
    }
    let mut out: Vec<String> = Vec::new();
    if present == 0 || dacl.is_null() {
        return Ok(out);
    }
    for index in 0..acl_info(dacl)?.AceCount {
        let (header, _) = acl_ace(dacl, index)?;
        // SAFETY: header 来自 GetAce，指向一条完整的 ACE。
        if unsafe { (*header).AceType } != ACCESS_ALLOWED_ACE_TYPE {
            continue;
        }
        let sid = sid_to_string(allow_ace_sid(header))?;
        if !out.contains(&sid) {
            out.push(sid);
        }
    }
    Ok(out)
}

/// 给**当前进程**的 DACL 为每个 SID 追加一条「仅 `PROCESS_QUERY_LIMITED_INFORMATION`」的
/// allow-ACE；该 SID 已有完整包含此权限的 allow-ACE 时跳过（幂等）。只修改自己的进程
/// DACL，不触碰任何其他对象。返回新增的 ACE 条数。
///
/// # Errors
/// SID 非法（在改动 DACL **之前**失败）/ `GetSecurityInfo` / `SetSecurityInfo` 等系统调用失败。
pub fn grant_process_query_access(sids: &[String]) -> Result<usize, FfiError> {
    let _guard = GRANT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // 1) 先解析全部 SID：任一非法即在改动 DACL 之前失败。
    let wanted: Vec<OwnedSid> = sids
        .iter()
        .map(String::as_str)
        .map(sid_from_string)
        .collect::<Result<_, _>>()?;
    let (dacl, _sd) = process_dacl()?;
    if dacl.is_null() {
        return Ok(0); // 没有 DACL = 不设限，任何身份本就能读取：无需追加
    }
    // 2) 过滤：重复项与已有完整授权的 SID 跳过（幂等）。
    let mut to_add: Vec<PSID> = Vec::new();
    for sid in &wanted {
        if to_add.iter().any(|known| {
            // SAFETY: 两个指针均为刚解析出的有效 SID。
            (unsafe { EqualSid(*known, sid.0) } != 0)
        }) {
            continue;
        }
        if count_grants(dacl, sid.0, PROCESS_QUERY_LIMITED_INFORMATION)? == 0 {
            to_add.push(sid.0);
        }
    }
    if to_add.is_empty() {
        return Ok(0);
    }
    // 3) 新 DACL = 既有 ACE 原样保留 + 新 ACE（每条按 4 字节对齐）。
    let info = acl_info(dacl)?;
    let ace_fixed = (std::mem::size_of::<ACCESS_ALLOWED_ACE>() - 4) as u32; // 头部 + 掩码；SidStart 即 SID 首字节
    let mut new_size = info.AclBytesInUse;
    for sid in &to_add {
        // SAFETY: sid 为有效 SID。
        new_size += (ace_fixed + unsafe { GetLengthSid(*sid) } + 3) & !3;
    }
    let mut buffer: Vec<u32> = vec![0u32; (new_size as usize).div_ceil(4)];
    let new_acl: *mut ACL = buffer.as_mut_ptr().cast::<ACL>();
    // SAFETY: buffer 为 Vec<u32>（4 字节对齐）且容量 ≥ sizeof(ACL)。
    if unsafe { InitializeAcl(new_acl, new_size, ACL_REVISION) } == 0 {
        return Err(last_error("InitializeAcl"));
    }
    for index in 0..info.AceCount {
        let (header, size) = acl_ace(dacl, index)?;
        // SAFETY: header/size 为既有 ACE 的指针与长度；新 ACL 已为全部 ACE 预留空间。
        if unsafe { AddAce(new_acl, ACL_REVISION, u32::MAX, header.cast(), size) } == 0 {
            return Err(last_error("AddAce"));
        }
    }
    for sid in &to_add {
        // SAFETY: sid 为有效 SID；新 ACL 已为其预留空间。
        if unsafe {
            AddAccessAllowedAceEx(
                new_acl,
                ACL_REVISION,
                0,
                PROCESS_QUERY_LIMITED_INFORMATION,
                *sid,
            )
        } == 0
        {
            return Err(last_error("AddAccessAllowedAceEx"));
        }
    }
    // 4) 写回自己的进程 DACL（只带 DACL_SECURITY_INFORMATION：所有者/组/SACL不变）。
    // SAFETY: GetCurrentProcess 为恒有效的伪句柄；new_acl 在本调用期间有效。
    let rc = unsafe {
        SetSecurityInfo(
            GetCurrentProcess(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            new_acl,
            std::ptr::null(),
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(FfiError {
            op: "SetSecurityInfo",
            code: rc,
        });
    }
    Ok(to_add.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 无人使用的 SID：保证测试进程的 DACL 里事先没有它（每个测试各用一个）。
    const NOBODY_A: &str = "S-1-5-99-424242-101";
    const NOBODY_B: &str = "S-1-5-99-424242-102";
    const NOBODY_C: &str = "S-1-5-99-424242-103";
    const NOBODY_D: &str = "S-1-5-99-424242-104";

    /// 恰好追加一条 ACE，幂等，且只含 PROCESS_QUERY_LIMITED_INFORMATION 一个权限位。
    #[test]
    fn grant_adds_exactly_one_query_limited_ace_and_is_idempotent() {
        let query = PROCESS_QUERY_LIMITED_INFORMATION;
        assert_eq!(
            process_dacl_grant_count(NOBODY_A, query).unwrap_or_else(|e| panic!("{e:?}")),
            0
        );
        assert_eq!(
            grant_process_query_access(&[NOBODY_A.to_string()]).unwrap_or_else(|e| panic!("{e:?}")),
            1
        );
        assert_eq!(
            process_dacl_grant_count(NOBODY_A, query).unwrap_or_else(|e| panic!("{e:?}")),
            1
        );
        // 幂等：第二次不再追加
        assert_eq!(
            grant_process_query_access(&[NOBODY_A.to_string()]).unwrap_or_else(|e| panic!("{e:?}")),
            0
        );
        assert_eq!(
            process_dacl_grant_count(NOBODY_A, query).unwrap_or_else(|e| panic!("{e:?}")),
            1
        );
        // 只授 PROCESS_QUERY_LIMITED_INFORMATION：不含 TERMINATE / VM_READ / WRITE_DAC 等任何一位
        for extra in [0x0001u32, 0x0010, 0x0002_0000, 0x0004_0000, 0x0008_0000] {
            assert_eq!(
                process_dacl_grant_count(NOBODY_A, query | extra)
                    .unwrap_or_else(|e| panic!("{e:?}")),
                0,
                "不得附带权限位 0x{extra:08X}"
            );
        }
    }

    /// 多个 SID 各得一条；空输入与重复输入都是 no-op。
    #[test]
    fn multiple_sids_each_get_one_ace_and_duplicates_are_noops() {
        let query = PROCESS_QUERY_LIMITED_INFORMATION;
        assert_eq!(
            grant_process_query_access(&[]).unwrap_or_else(|e| panic!("{e:?}")),
            0
        );
        assert_eq!(
            grant_process_query_access(&[
                NOBODY_B.to_string(),
                NOBODY_C.to_string(),
                NOBODY_B.to_string()
            ])
            .unwrap_or_else(|e| panic!("{e:?}")),
            2
        );
        assert_eq!(
            process_dacl_grant_count(NOBODY_B, query).unwrap_or_else(|e| panic!("{e:?}")),
            1
        );
        assert_eq!(
            process_dacl_grant_count(NOBODY_C, query).unwrap_or_else(|e| panic!("{e:?}")),
            1
        );
    }

    /// 非法 SID：报错且 DACL 不变。
    #[test]
    fn invalid_sid_is_rejected_before_touching_the_dacl() {
        let err = match grant_process_query_access(&[NOBODY_D.to_string(), "not-a-sid".into()]) {
            Err(e) => e,
            Ok(n) => panic!("非法 SID 必须报错（却返回新增 {n} 条）"),
        };
        assert_eq!(err.op, "ConvertStringSidToSidW", "{err:?}");
        assert_eq!(
            process_dacl_grant_count(NOBODY_D, PROCESS_QUERY_LIMITED_INFORMATION)
                .unwrap_or_else(|e| panic!("{e:?}")),
            0
        );
        assert!(process_dacl_grant_count("not-a-sid", PROCESS_QUERY_LIMITED_INFORMATION).is_err());
    }

    /// 读写并发：一个线程连续自授权，四个线程同时读 DACL——读取方不得出错
    /// （2026-11-24 全量测试中约 1/75 轮出现 `process_dacl_grant_count` 返回 Err：
    /// 读取与 `SetSecurityInfo` 并发）。
    #[test]
    fn concurrent_reads_during_grants_never_fail() {
        const SID_COUNT: u32 = 150;
        const READS: u32 = 3000;
        let writer = std::thread::spawn(|| {
            for i in 0..SID_COUNT {
                grant_process_query_access(&[format!("S-1-5-99-424243-{i}")])
                    .unwrap_or_else(|e| panic!("grant {i}: {e:?}"));
            }
        });
        let readers: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    let mut errors = Vec::new();
                    for _ in 0..READS {
                        if let Err(e) = process_dacl_grant_count(
                            "S-1-5-99-424242-105",
                            PROCESS_QUERY_LIMITED_INFORMATION,
                        ) {
                            errors.push(format!("{e:?}"));
                        }
                    }
                    errors
                })
            })
            .collect();
        writer
            .join()
            .unwrap_or_else(|e| panic!("writer panicked: {e:?}"));
        let mut total_errors = 0usize;
        let mut first: Option<String> = None;
        for reader in readers {
            for e in reader
                .join()
                .unwrap_or_else(|p| panic!("reader panicked: {p:?}"))
            {
                total_errors += 1;
                first.get_or_insert(e);
            }
        }
        assert_eq!(
            total_errors, 0,
            "读取方在并发自授权期间出错，首例：{first:?}"
        );
        // 写入的 SID 最终都在
        for i in 0..SID_COUNT {
            assert_eq!(
                process_dacl_grant_count(
                    &format!("S-1-5-99-424243-{i}"),
                    PROCESS_QUERY_LIMITED_INFORMATION
                )
                .unwrap_or_else(|e| panic!("{e:?}")),
                1
            );
        }
    }

    /// SDDL 解析：缩写展开为 SID，deny-ACE 不计入，按首次出现顺序。
    #[test]
    fn sddl_allow_sids_expands_aliases_and_skips_deny_aces() {
        let sids = sddl_allow_sids(
            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)(D;;GA;;;BU)(A;;GRGW;;;S-1-5-80-1-2-3-4-5)(A;;GRGW;;;IU)",
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(
            sids,
            vec![
                "S-1-5-18",           // SY
                "S-1-5-32-544",       // BA
                "S-1-5-19",           // LS
                "S-1-5-80-1-2-3-4-5", // per-service style SID
                "S-1-5-4",            // IU (interactive)
            ]
        );
        assert!(sddl_allow_sids("not an sddl").is_err());
    }
}
