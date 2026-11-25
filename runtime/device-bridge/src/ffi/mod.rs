//! Win32 FFI 薄封装——本 crate 唯一允许 `unsafe` 的模块（crate 级
//! `#![deny(unsafe_code)]`，本模块定向豁免）。
#![allow(unsafe_code)]
//!
//! 设计约束（M1-T4 决策，见 run decision.md / ADR-012 §3）：
//! - **每个包装函数都是安全 API**：`unsafe` 仅限单个 Win32 调用点，逐调用
//!   附 SAFETY 注释；调用方无需接触裸句柄语义。
//! - **句柄所有权**：管道句柄以 [`std::os::windows::io::OwnedHandle`] 交还
//!   （Drop 自动 CloseHandle——P1-2「无泄漏」的结构性保证）。
//! - **禁止手写异步 I/O 引擎**（P1-2 红线）：本模块**不提供** ReadFile/
//!   WriteFile/CancelIo 的裸封装——重叠 I/O 由 tokio 引擎承担（其句柄关闭
//!   即取消所有未决 I/O，无 use-after-free 窗口；详见 `server.rs` 模块注释）。
//! - 查询类 API 失败即返回 [`FfiError`]，调用方决定 fail-closed 或降级记录
//!   （跨会话 token 查询按 M0-T4 V3 结论预期会失败——那是身份模型的既定边界，
//!   不是缺陷）。

use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};

use tokio::net::windows::named_pipe::NamedPipeServer;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::ProcessPrng;
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, GetProcessTimes, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

mod process_acl;
pub use process_acl::{grant_process_query_access, process_dacl_grant_count, sddl_allow_sids};

/// FFI 操作失败（op = 稳定操作名；code = Win32 LastError）。
#[derive(Debug, Clone)]
pub struct FfiError {
    /// 稳定操作名（如 `CreateNamedPipeW`）。
    pub op: &'static str,
    /// Win32 LastError 代码。
    pub code: u32,
}

impl std::fmt::Display for FfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} failed with win32 error {}", self.op, self.code)
    }
}

impl std::error::Error for FfiError {}

fn last_error(op: &'static str) -> FfiError {
    // SAFETY: GetLastError 无前置条件（线程局部）。
    let code = unsafe { GetLastError() };
    FfiError { op, code }
}

/// UTF-16（NUL 结尾）宽字符串。
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// FILETIME → 100ns 计数 u64。
fn filetime_100ns(ft: &FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

/// 进程 CPU 时间（100ns 计数，单调累计）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessCpuTimes {
    /// 用户态累计。
    pub user_100ns: u64,
    /// 内核态累计。
    pub kernel_100ns: u64,
}

/// 进程内存快照（字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessMemory {
    /// 工作集。
    pub working_set: u64,
    /// 私有提交（PagefileUsage）。
    pub private_bytes: u64,
    /// 工作集峰值（PeakWorkingSetSize）。
    pub peak_working_set: u64,
    /// 私有提交峰值（PeakPagefileUsage）。
    pub peak_private_bytes: u64,
}

/// 以显式 SDDL DACL 创建命名管道实例（字节模式 + 重叠 I/O 由调用方组合进
/// `open_mode`/`pipe_mode`）。
///
/// 返回的 [`OwnedHandle`] 关闭时自动 CloseHandle。
///
/// # Errors
/// SDDL 解析或 CreateNamedPipeW 失败（含 FIRST_INSTANCE 名称被抢占 →
/// ERROR_ACCESS_DENIED——服务端必须视为「拒绝降级」而非重试，ADR-012 S3）。
pub fn create_named_pipe_w(
    name: &str,
    open_mode: u32,
    pipe_mode: u32,
    max_instances: u32,
    out_buf: u32,
    in_buf: u32,
    sddl: Option<&str>,
) -> Result<OwnedHandle, FfiError> {
    let wide_name = to_wide(name);
    let wide_sddl = sddl.map(to_wide);

    // SDDL → SECURITY_DESCRIPTOR（LocalFree 归属本函数，两分支统一释放）。
    let sd_ptr: *mut core::ffi::c_void = match &wide_sddl {
        Some(sddl_wide) => {
            let mut sd: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: sddl_wide 为合法 NUL 结尾宽字符串；输出指针由本函数 LocalFree。
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_wide.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(last_error("ConvertStringSecurityDescriptor"));
            }
            sd
        }
        None => std::ptr::null_mut(),
    };

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd_ptr,
        bInheritHandle: 0,
    };
    // SAFETY: wide_name NUL 结尾；sa 指向栈上合法结构；成功句柄交 OwnedHandle。
    let handle = unsafe {
        CreateNamedPipeW(
            wide_name.as_ptr(),
            open_mode,
            pipe_mode,
            max_instances,
            out_buf,
            in_buf,
            0, // nDefaultTimeOut=0（默认 50ms，读写超时由上层实现）
            &sa,
        )
    };
    let create_err = if handle.is_null() || handle as usize == usize::MAX {
        Some(last_error("CreateNamedPipeW"))
    } else {
        None
    };
    if sd_ptr.is_null() {
        // SAFETY: LocalFree(NULL) 无操作；此处仅在有 SD 时释放。
    } else {
        // SAFETY: sd_ptr 来自成功的 ConvertStringSecurityDescriptor，归属本函数。
        unsafe { LocalFree(sd_ptr) };
    }
    if let Some(e) = create_err {
        return Err(e);
    }
    // SAFETY: handle 非 INVALID_HANDLE_VALUE（上方已检查），所有权移交 OwnedHandle。
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// FILE_FLAG_FIRST_PIPE_INSTANCE（导出供调用方组合 open_mode；本模块不隐藏语义）。
pub const FIRST_PIPE_INSTANCE: u32 = FILE_FLAG_FIRST_PIPE_INSTANCE;

/// FILE_FLAG_OVERLAPPED（tokio 引擎要求：异步句柄必须带此标志，ADR-012 S5/P1-2）。
pub const OVERLAPPED: u32 = FILE_FLAG_OVERLAPPED;

/// [`OwnedHandle`]（来自 [`create_named_pipe_w`]）移交给 tokio 异步引擎。
///
/// 所有权完整移交：成功后 tokio 负责 CloseHandle；若 tokio 注册失败（如
/// 运行时未启用 IO driver），句柄在返回错误前被重新接管并关闭（不泄漏）。
///
/// # Errors
/// tokio PollEvented 注册失败（运行时无 IO driver 等）。
pub fn pipe_handle_to_tokio_server(handle: OwnedHandle) -> std::io::Result<NamedPipeServer> {
    let raw = handle.into_raw_handle();
    // SAFETY: raw 为 CreateNamedPipeW 返回的合法重叠管道句柄，所有权随
    // into_raw_handle 交出；成功后由 tokio 独占并在 Drop 时 CloseHandle。
    match unsafe { NamedPipeServer::from_raw_handle(raw) } {
        Ok(server) => Ok(server),
        Err(e) => {
            // SAFETY: tokio 注册失败未消耗句柄，重新接管以保证 Drop 关闭（不泄漏）。
            drop(unsafe { OwnedHandle::from_raw_handle(raw) });
            Err(e)
        }
    }
}

/// 查询管道对端进程 PID。
///
/// - 服务端句柄 → 客户端 PID（`GetNamedPipeClientProcessId`）。
/// - 客户端句柄 → 服务端 PID（`GetNamedPipeServerProcessId`，S3 冒名防护输入）。
///
/// # Errors
/// 管道尚未连接或系统调用失败。
pub fn pipe_peer_pid(
    handle: std::os::windows::io::BorrowedHandle<'_>,
    client_side: bool,
) -> Result<u32, FfiError> {
    let mut pid: u32 = 0;
    let raw = handle.as_raw_handle() as HANDLE;
    if client_side {
        // SAFETY: raw 为调用方借用的有效管道句柄；输出指针指向栈上 u32。
        if unsafe { GetNamedPipeServerProcessId(raw, &mut pid) } == 0 {
            return Err(last_error("GetNamedPipeServerProcessId"));
        }
    } else {
        // SAFETY: 同上。
        if unsafe { GetNamedPipeClientProcessId(raw, &mut pid) } == 0 {
            return Err(last_error("GetNamedPipeClientProcessId"));
        }
    }
    Ok(pid)
}

/// 进程映像完整路径（客户端侧服务端校验的对照基准，S3）。
///
/// # Errors
/// OpenProcess / QueryFullProcessImageNameW 失败（如权限不足或进程已退出）。
pub fn process_image_path(pid: u32) -> Result<String, FfiError> {
    // SAFETY: OpenProcess 常规调用；句柄在本函数内 CloseHandle。
    let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc.is_null() {
        return Err(last_error("OpenProcess"));
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: buf/len 为合法输出缓冲与容量。
    let ok =
        unsafe { QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
    // SAFETY: proc 来自成功的 OpenProcess，归属本函数。
    unsafe { CloseHandle(proc) };
    if ok == 0 {
        return Err(last_error("QueryFullProcessImageNameW"));
    }
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

/// 当前 QPC 时间换算为纳秒（Windows 全机单调时钟，跨进程可比——
/// M1-T4 §2 设计问题 2 的「跨进程时间测量方法」答案：服务端以 QPC 写
/// `pts_ns`，客户端以 QPC 读到达时刻，二者直接相减得端到端时延）。
///
/// # Errors
/// QueryPerformanceCounter / QueryPerformanceFrequency 失败。
pub fn qpc_now_ns() -> Result<u64, FfiError> {
    let mut freq: i64 = 0;
    let mut now: i64 = 0;
    // SAFETY: 两个 i64 输出槽均为栈上合法。
    if unsafe { QueryPerformanceFrequency(&mut freq) } == 0 {
        return Err(last_error("QueryPerformanceFrequency"));
    }
    // SAFETY: 同上。
    if unsafe { QueryPerformanceCounter(&mut now) } == 0 {
        return Err(last_error("QueryPerformanceCounter"));
    }
    debug_assert!(freq > 0);
    Ok(u128::from(now as u64)
        .wrapping_mul(1_000_000_000)
        .checked_div(u128::from(freq as u64))
        .unwrap_or(0) as u64)
}

/// 进程主令牌的 User SID 字符串（如 `S-1-5-19`）。
///
/// 跨会话查询按 M0-T4 V3 预期失败（gle 非零）——调用方应将其视为「不可验证」
/// 而非「已验证失败」，信任边界由 DACL 承担（ADR-012 S1/S4）。
///
/// # Errors
/// OpenProcess / OpenProcessToken / GetTokenInformation / ConvertSidToStringSidW 失败。
pub fn process_sid_string(pid: u32) -> Result<String, FfiError> {
    // SAFETY: OpenProcess 常规调用；句柄在本函数内 CloseHandle。
    let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc.is_null() {
        return Err(last_error("OpenProcess"));
    }
    let result = (|| {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: proc 有效；token 输出指针合法。
        if unsafe { OpenProcessToken(proc, TOKEN_QUERY, &mut token) } == 0 {
            return Err(last_error("OpenProcessToken"));
        }
        let mut needed: u32 = 0;
        // SAFETY: token 有效；首次调用以 None/0 探询所需缓冲大小（预期失败）。
        unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
        let mut buf = vec![0u8; needed as usize];
        // SAFETY: buf 按探询大小分配；token 有效。
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            return Err(last_error("GetTokenInformation"));
        }
        #[repr(C)]
        struct TokenUserHeader {
            user: windows_sys::Win32::Security::SID_AND_ATTRIBUTES,
        }
        // SAFETY: buf 内容由 GetTokenInformation 按 TokenUser 结构写入；读取按契约。
        let header = unsafe { &*(buf.as_ptr().cast::<TokenUserHeader>()) };
        let mut str_ptr: windows_sys::core::PWSTR = std::ptr::null_mut();
        // SAFETY: header.user.Sid 指向 buf 内合法 SID；str_ptr 由 LocalFree 释放。
        if unsafe { ConvertSidToStringSidW(header.user.Sid, &mut str_ptr) } == 0 {
            return Err(last_error("ConvertSidToStringSidW"));
        }
        // SAFETY: str_ptr 为 NUL 结尾宽字符串。
        let s = unsafe {
            let mut len = 0usize;
            while *str_ptr.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(str_ptr, len))
        };
        // SAFETY: str_ptr 来自成功的 ConvertSidToStringSidW，归属本函数。
        unsafe { LocalFree(str_ptr.cast()) };
        Ok(s)
    })();
    // SAFETY: proc 来自成功的 OpenProcess，归属本函数。
    unsafe { CloseHandle(proc) };
    result
}

/// CSPRNG 随机字节（ProcessPrng，challenge 生成用）。
///
/// # Errors
/// 系统调用失败（实践中不可达，但按纪律处理）。
pub fn random_bytes(buf: &mut [u8]) -> Result<(), FfiError> {
    // SAFETY: buf 为调用方持有的合法可写缓冲。
    if unsafe { ProcessPrng(buf.as_mut_ptr(), buf.len()) } == 0 {
        return Err(last_error("ProcessPrng"));
    }
    Ok(())
}

/// 当前进程 CPU 累计时间（P1-3 CPU 增量测量的原始输入）。
///
/// # Errors
/// GetProcessTimes 失败。
pub fn current_process_cpu_times() -> Result<ProcessCpuTimes, FfiError> {
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = creation;
    let mut kernel = creation;
    let mut user = creation;
    // SAFETY: GetCurrentProcess 返回伪句柄（恒有效，无需关闭）。
    let pseudo = unsafe { GetCurrentProcess() };
    // SAFETY: 四个 FILETIME 输出槽均为栈上合法。
    if unsafe { GetProcessTimes(pseudo, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(last_error("GetProcessTimes"));
    }
    Ok(ProcessCpuTimes {
        user_100ns: filetime_100ns(&user),
        kernel_100ns: filetime_100ns(&kernel),
    })
}

/// 当前进程内存快照（P1-3 内存峰值的原始输入）。
///
/// # Errors
/// K32GetProcessMemoryInfo 失败。
pub fn current_process_memory() -> Result<ProcessMemory, FfiError> {
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        PageFaultCount: 0,
        PeakWorkingSetSize: 0,
        WorkingSetSize: 0,
        QuotaPeakPagedPoolUsage: 0,
        QuotaPagedPoolUsage: 0,
        QuotaPeakNonPagedPoolUsage: 0,
        QuotaNonPagedPoolUsage: 0,
        PagefileUsage: 0,
        PeakPagefileUsage: 0,
    };
    // SAFETY: GetCurrentProcess 返回伪句柄（恒有效，无需关闭）。
    let pseudo = unsafe { GetCurrentProcess() };
    // SAFETY: counters 为栈上合法结构且 cb 已填。
    if unsafe { K32GetProcessMemoryInfo(pseudo, &mut counters, counters.cb) } == 0 {
        return Err(last_error("K32GetProcessMemoryInfo"));
    }
    Ok(ProcessMemory {
        working_set: counters.WorkingSetSize as u64,
        private_bytes: counters.PagefileUsage as u64,
        peak_working_set: counters.PeakWorkingSetSize as u64,
        peak_private_bytes: counters.PeakPagefileUsage as u64,
    })
}

/// 当前进程句柄数（P1-2 泄漏断言：循环前后计数须稳定 ≤1 波动）。
///
/// # Errors
/// GetProcessHandleCount 失败。
pub fn current_process_handle_count() -> Result<u32, FfiError> {
    let mut count: u32 = 0;
    // SAFETY: GetCurrentProcess 返回伪句柄（恒有效，无需关闭）。
    let pseudo = unsafe { GetCurrentProcess() };
    // SAFETY: 伪句柄无生命周期约束；输出指针合法。
    if unsafe { GetProcessHandleCount(pseudo, &mut count) } == 0 {
        return Err(last_error("GetProcessHandleCount"));
    }
    Ok(count)
}

/// 当前进程线程数（TH32CS_SNAPTHREAD 快照遍历——P1-2 线程退出断言：
/// 连接/断开循环前后线程数不得增长）。
///
/// # Errors
/// 快照创建或 Thread32First 失败。
pub fn current_process_thread_count() -> Result<u32, FfiError> {
    let pid = std::process::id();
    // SAFETY: TH32CS_SNAPTHREAD 系统级快照（th32ProcessID=0 = 全部进程）；
    // 失败返回 INVALID_HANDLE_VALUE。
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return Err(last_error("CreateToolhelp32Snapshot"));
    }
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    // SAFETY: entry.dwSize 已按结构体大小初始化；snap 为合法快照句柄。
    if unsafe { Thread32First(snap, &mut entry) } == 0 {
        let e = last_error("Thread32First");
        // SAFETY: 快照遍历失败，句柄归本函数关闭。
        unsafe { CloseHandle(snap) };
        return Err(e);
    }
    let mut count: u32 = 0;
    loop {
        if entry.th32OwnerProcessID == pid {
            count += 1;
        }
        // SAFETY: 同上（Thread32Next 以返回 0 表示遍历结束）。
        if unsafe { Thread32Next(snap, &mut entry) } == 0 {
            break;
        }
    }
    // SAFETY: 遍历完毕，快照句柄归本函数关闭。
    unsafe { CloseHandle(snap) };
    Ok(count)
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::AsHandle;

    use super::{
        create_named_pipe_w, current_process_cpu_times, current_process_handle_count,
        current_process_memory, current_process_thread_count, pipe_peer_pid, process_image_path,
        process_sid_string, qpc_now_ns, random_bytes, FIRST_PIPE_INSTANCE,
    };

    /// PIPE_ACCESS_DUPLEX（服务端 open_mode 组合的最常用值）。
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    /// PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT（字节模式基线）。
    const PIPE_MODE_BYTE: u32 = 0x0000_0000;

    /// 测试专用管道名（`\\.\\pipe\shutu-t3-<pid>-<后缀>`，避免跨测试冲突）。
    fn test_pipe_name(suffix: &str) -> String {
        format!("\\\\.\\pipe\\shutu-t3-{}-{suffix}", std::process::id())
    }

    /// 有效 SDDL（当前用户 GRGW）能解析并创建出管道实例（句柄 Drop 即关闭）。
    #[test]
    fn valid_sddl_creates_pipe_instance() {
        let sid = process_sid_string(std::process::id())
            .unwrap_or_else(|e| panic!("process_sid_string failed: {e}"));
        let sddl = format!("D:P(A;;GRGW;;;{sid})");
        let handle = create_named_pipe_w(
            &test_pipe_name("sddl-ok"),
            PIPE_ACCESS_DUPLEX | FIRST_PIPE_INSTANCE,
            PIPE_MODE_BYTE,
            1,
            4096,
            4096,
            Some(&sddl),
        )
        .unwrap_or_else(|e| panic!("create_named_pipe_w failed: {e}"));
        drop(handle);
    }

    /// 非法 SDDL 必须 fail-closed（不产生半初始化句柄）。
    #[test]
    fn invalid_sddl_fails_closed() {
        let err = create_named_pipe_w(
            &test_pipe_name("sddl-bad"),
            PIPE_ACCESS_DUPLEX,
            PIPE_MODE_BYTE,
            1,
            4096,
            4096,
            Some("D:P(A;;GRGW;;;NOT_A_SID)"),
        );
        assert!(
            err.is_err(),
            "非法 SDDL 必须被 ConvertStringSecurityDescriptor 拒绝"
        );
    }

    /// FIRST_PIPE_INSTANCE：同名第二实例必须被系统拒绝（S3 抢占防护语义）。
    #[test]
    fn first_pipe_instance_blocks_second_instance() {
        let name = test_pipe_name("first-instance");
        let first = create_named_pipe_w(
            &name,
            PIPE_ACCESS_DUPLEX | FIRST_PIPE_INSTANCE,
            PIPE_MODE_BYTE,
            2,
            4096,
            4096,
            None,
        )
        .unwrap_or_else(|e| panic!("first instance failed: {e}"));
        let second = create_named_pipe_w(
            &name,
            PIPE_ACCESS_DUPLEX | FIRST_PIPE_INSTANCE,
            PIPE_MODE_BYTE,
            2,
            4096,
            4096,
            None,
        );
        assert!(
            second.is_err(),
            "同进程同名 SECOND instance 携带 FIRST 标志必须失败"
        );
        drop(first);
    }

    /// 未连接的监听实例查询对端 PID 必须失败（fail-closed，不返回 0）。
    #[test]
    fn peer_pid_on_unconnected_pipe_fails() {
        let handle = create_named_pipe_w(
            &test_pipe_name("peer-pid"),
            PIPE_ACCESS_DUPLEX,
            PIPE_MODE_BYTE,
            1,
            4096,
            4096,
            None,
        )
        .unwrap_or_else(|e| panic!("create failed: {e}"));
        let err = pipe_peer_pid(handle.as_handle(), false);
        assert!(err.is_err(), "未连接实例不得返回对端 PID");
    }

    /// ProcessPrng 输出非确定（32 字节两次调用不可能全等）。
    #[test]
    fn random_bytes_is_non_deterministic() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        random_bytes(&mut a).unwrap_or_else(|e| panic!("random_bytes(a) failed: {e}"));
        random_bytes(&mut b).unwrap_or_else(|e| panic!("random_bytes(b) failed: {e}"));
        assert_ne!(a, b, "两次 CSPRNG 输出不可能全等");
    }

    /// 自身 SID 字符串为 S-1-* 格式（本机真实查询路径）。
    #[test]
    fn own_sid_string_is_wellformed() {
        let sid = process_sid_string(std::process::id())
            .unwrap_or_else(|e| panic!("process_sid_string failed: {e}"));
        assert!(sid.starts_with("S-1-"), "SID 字符串格式异常: {sid}");
    }

    /// 自身映像路径存在且含进程自身 exe 名（client 侧服务端校验的对照基准）。
    #[test]
    fn own_image_path_resolves() {
        let path = process_image_path(std::process::id())
            .unwrap_or_else(|e| panic!("process_image_path failed: {e}"));
        assert!(
            std::path::Path::new(&path).is_file(),
            "映像路径不存在: {path}"
        );
    }

    /// CPU/内存/句柄查询返回健全值（P1-3 测量输入可用性）。
    #[test]
    fn process_metrics_are_sane() {
        // Windows（tickless）对进程 CPU 时间按时钟滴答惰性入账：空闲/短命进程的
        // user/kernel 可合法地保持 0（实测 GetProcessTimes 成功返回 0/0）。自旋
        // 50ms 制造确定性计费窗口（强制滴答出现）——与 P1-3 实测「预热后测差值」
        // 的用法一致；睡眠等待不会入账，不可用作预热。
        let spin_start = std::time::Instant::now();
        while spin_start.elapsed() < std::time::Duration::from_millis(50) {
            std::hint::black_box(());
        }
        let cpu = current_process_cpu_times().unwrap_or_else(|e| panic!("cpu_times failed: {e}"));
        assert!(cpu.user_100ns + cpu.kernel_100ns > 0, "CPU 累计必须为正");
        let mem = current_process_memory().unwrap_or_else(|e| panic!("memory failed: {e}"));
        assert!(mem.working_set > 0, "工作集必须为正");
        assert!(mem.private_bytes > 0, "私有提交必须为正");
        assert!(
            mem.peak_working_set >= mem.working_set,
            "工作集峰值必须 ≥ 当前值"
        );
        assert!(
            mem.peak_private_bytes >= mem.private_bytes,
            "私有提交峰值必须 ≥ 当前值"
        );
        let handles =
            current_process_handle_count().unwrap_or_else(|e| panic!("handle_count failed: {e}"));
        assert!(handles > 10 && handles < 100_000, "句柄数异常: {handles}");
    }

    /// QPC 纳秒时钟：正值 + 单调（跨进程时延测量的基准，P1-3）。
    #[test]
    fn qpc_now_ns_is_positive_and_monotonic() {
        let a = qpc_now_ns().unwrap_or_else(|e| panic!("qpc failed: {e}"));
        assert!(a > 0, "QPC 必须为正: {a}");
        let b = qpc_now_ns().unwrap_or_else(|e| panic!("qpc failed: {e}"));
        assert!(b >= a, "QPC 必须单调: {a} -> {b}");
    }

    /// 隔离对照：**纯同步**（无 tokio/IOCP）命名管道回显——定位问题层次。
    #[test]
    fn sync_pipe_echo() {
        use std::io::{Read, Write};
        let name = test_pipe_name("sync-echo");
        // DUPLEX 阻塞模式（无 OVERLAPPED）
        let handle = create_named_pipe_w(&name, 3u32, 0u32, 1, 4096, 4096, None)
            .unwrap_or_else(|e| panic!("create failed: {e}"));
        let mut server = std::fs::File::from(handle);
        let mut client = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&name)
            .unwrap_or_else(|e| panic!("client open failed: {e}"));
        client
            .write_all(b"PING")
            .unwrap_or_else(|e| panic!("client write: {e:?}"));
        let mut buf = [0u8; 4];
        server
            .read_exact(&mut buf)
            .unwrap_or_else(|e| panic!("server read: {e:?}"));
        assert_eq!(&buf, b"PING");
    }

    /// 线程计数：正值 + 合理上界（测试进程快照遍历正确性的最低要求）。
    #[test]
    fn current_thread_count_is_positive_and_sane() {
        let n = current_process_thread_count()
            .unwrap_or_else(|e| panic!("current_process_thread_count failed: {e}"));
        assert!(n > 0, "任何活进程线程数必须为正");
        assert!(n <= 512, "测试进程线程数异常: {n}");
    }
}
