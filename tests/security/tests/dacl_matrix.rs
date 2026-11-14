//! P1-1 §4-1~§4-5：DACL 权限位实证矩阵 + 名称抢占 + REJECT_REMOTE + 未授权 SID。
//!
//! 全部为真实 OS 访问检查（CreateFile / CreateNamedPipeW 的 Actual access
//! check），无 Mock。核心事实（§4-2）：FILE_GENERIC_WRITE 包含
//! FILE_CREATE_PIPE_INSTANCE——因此 GRGW 不是最小授权；名称级防护
//! （FILE_FLAG_FIRST_PIPE_INSTANCE）是必要兜底。本矩阵用同令牌在不同
//! 授予下的成败差异实证该位差。

use std::fs::OpenOptions;
use std::io::{Read, Write};

use device_bridge::ffi::{self, FIRST_PIPE_INSTANCE};

/// PIPE_ACCESS_DUPLEX。
const DUPLEX: u32 = 0x0000_0003;
/// PIPE_ACCESS_INBOUND（客户端写）。
const INBOUND: u32 = 0x0000_0001;
/// PIPE_REJECT_REMOTE_CLIENTS（pipe_mode 位）。
const REJECT_REMOTE: u32 = 0x0000_0008;

fn test_name(suffix: &str) -> String {
    format!(r"\\.\pipe\shutu-t7-dacl-{suffix}-{}", std::process::id())
}

fn own_sid() -> String {
    ffi::process_sid_string(std::process::id()).unwrap_or_else(|e| panic!("sid: {e}"))
}

fn create(
    name: &str,
    open_mode_base: u32,
    sddl: &str,
    max_instances: u32,
    use_first: bool,
) -> std::os::windows::io::OwnedHandle {
    let open_mode = open_mode_base | if use_first { FIRST_PIPE_INSTANCE } else { 0 };
    let sddl_owned = sddl.to_string();
    ffi::create_named_pipe_w(
        name,
        open_mode,
        0u32,
        max_instances,
        4096,
        4096,
        Some(&sddl_owned),
    )
    .unwrap_or_else(|e| panic!("create({name}): {e}"))
}

/// 尝试以指定访问权打开客户端（read→GENERIC_READ，write→GENERIC_WRITE）。
fn try_open(name: &str, read: bool, write: bool) -> Result<std::fs::File, std::io::Error> {
    OpenOptions::new().read(read).write(write).open(name)
}

fn denied(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied
}

/// GR-only：读开成功、写开与读写开被拒。
#[test]
fn grant_gr_only_allows_read_denies_write() {
    let name = test_name("gr-only");
    let sid = own_sid();
    let server = create(&name, DUPLEX, &format!("D:P(A;;GR;;;{sid})"), 1, false);
    let r = try_open(&name, true, false).unwrap_or_else(|e| panic!("只读开被拒: {e}"));
    drop(r);
    match try_open(&name, false, true) {
        Err(e) => assert!(denied(&e), "GR-only 下写开必须 ACCESS_DENIED: {e}"),
        Ok(_) => panic!("GR-only 下写开必须 ACCESS_DENIED——却被授予"),
    }
    match try_open(&name, true, true) {
        Err(e) => assert!(denied(&e), "GR-only 下读写开必须 ACCESS_DENIED: {e}"),
        Ok(_) => panic!("GR-only 下读写开必须 ACCESS_DENIED——却被授予"),
    }
    drop(server);
}

/// GW-only 实证（18 组合方向×授予矩阵实测，见 run decision.md）：
/// FILE_GENERIC_WRITE **不含** FILE_READ_ATTRIBUTES（属 FILE_GENERIC_READ）
/// ——管道客户端写向开（INBOUND 服务端 + GENERIC_WRITE）在仅有 GW 授予时
/// 被拒；写向接入必须 GW+GR。因此「最小写授权」不能是裸 GW，
/// 产品 DACL（GRGW）是可接入的最低组合——但 GRGW 同时走私
/// FILE_CREATE_PIPE_INSTANCE（见邻测）→ 名称级 FIRST-instance 防护必要。
#[test]
fn gw_only_denies_all_client_opens_write_needs_gw_plus_gr() {
    let sid = own_sid();
    // DUPLEX + GW-only：任何客户端开都被拒（写开缺 READ_ATTRIBUTES）
    let name = test_name("gw-all-deny");
    let server = create(&name, DUPLEX, &format!("D:P(A;;GW;;;{sid})"), 1, false);
    for (label, r, w) in [("ro", true, false), ("wo", false, true), ("rw", true, true)] {
        match try_open(&name, r, w) {
            Err(e) => assert!(denied(&e), "GW-only {label} 开应 ACCESS_DENIED: {e}"),
            Ok(_) => panic!("GW-only {label} 开竟成功——授予矩阵认知失效"),
        }
    }
    drop(server);
    // INBOUND + GW-only：写向开仍被拒（缺 READ_ATTRIBUTES——GW 独有缺口）
    let name_in = test_name("gw-inbound");
    let server_in = create(&name_in, INBOUND, &format!("D:P(A;;GW;;;{sid})"), 1, false);
    match try_open(&name_in, false, true) {
        Err(e) => assert!(denied(&e), "INBOUND+GW-only 写开应 ACCESS_DENIED: {e}"),
        Ok(_) => panic!("INBOUND+GW-only 写开竟成功——FILE_GENERIC_WRITE 认知失效"),
    }
    drop(server_in);
    // INBOUND + GWGR（写向最小组合）：写向开成功
    let name_in2 = test_name("gwgr-inbound");
    let server_in2 = create(
        &name_in2,
        INBOUND,
        &format!("D:P(A;;GRGW;;;{sid})"),
        1,
        false,
    );
    let wo = try_open(&name_in2, false, true)
        .unwrap_or_else(|e| panic!("INBOUND+GRGW 写开必须成功: {e}"));
    drop(wo);
    drop(server_in2);
}

/// 产品基线：GRGW（当前用户）+ DUPLEX + 读写开 = 完整可用（conn 全双工
/// 通道的授权前提；一次只开一个客户端避免实例自占）。
#[test]
fn grant_grgw_allows_full_duplex_client_open() {
    let name = test_name("grgw-duplex");
    let sid = own_sid();
    let server = create(&name, DUPLEX, &format!("D:P(A;;GRGW;;;{sid})"), 1, false);
    let rw =
        try_open(&name, true, true).unwrap_or_else(|e| panic!("GRGW DUPLEX 读写开必须成功: {e}"));
    drop(rw);
    drop(server);
}

/// §4-2 实证：GR 不含 FILE_CREATE_PIPE_INSTANCE（第二次建实例被拒）；
/// GW（及 GRGW）**包含**——同令牌可再建实例。因此 GRGW 不是最小授权，
/// 名称级防护（FIRST instance）是必要兜底（ADR-012 决策的实证依据）。
#[test]
fn gw_bit_implies_create_pipe_instance_gr_does_not() {
    let sid = own_sid();
    // GR-only：max_instances=2，占实例 1 后再建实例 2 → DACL 拒（无建实例权）
    {
        let name = test_name("gr-nocreate");
        let server = create(&name, DUPLEX, &format!("D:P(A;;GR;;;{sid})"), 2, false);
        let second = ffi::create_named_pipe_w(&name, DUPLEX, 0, 2, 4096, 4096, None);
        match second {
            Err(e) => assert_eq!(e.code, 5, "GR-only 应 ACCESS_DENIED(5): {e}"),
            Ok(_) => panic!("GR-only 授予下竟可再建实例——FILE_CREATE_PIPE_INSTANCE 泄漏"),
        }
        drop(server);
    }
    // GRGW：同场景再建实例成功 → GW 位携带 FILE_CREATE_PIPE_INSTANCE
    {
        let name = test_name("grgw-create");
        let server = create(&name, DUPLEX, &format!("D:P(A;;GRGW;;;{sid})"), 2, false);
        let second = ffi::create_named_pipe_w(&name, DUPLEX, 0, 2, 4096, 4096, None)
            .unwrap_or_else(|e| panic!("GRGW 授予下再建实例应成功: {e}"));
        drop(second);
        drop(server);
    }
}

/// §4-3 抢占方向：攻击者先占名（无 FIRST）→ 合法服务端带 FIRST 创建必须
/// fail-closed（ACCESS_DENIED，不得降级重试）。
#[test]
fn attacker_squat_blocks_legit_first_instance_server() {
    let name = test_name("squat");
    let sid = own_sid();
    let sddl = format!("D:P(A;;GRGW;;;{sid})");
    // 攻击者：先建（无 FIRST 标志）
    let attacker = create(&name, DUPLEX, &sddl, 1, false);
    // 合法服务端：FIRST instance 标志 → 名称已被占 → 拒绝
    let legit = ffi::create_named_pipe_w(
        &name,
        DUPLEX | FIRST_PIPE_INSTANCE,
        0,
        1,
        4096,
        4096,
        Some(&sddl),
    );
    match legit {
        Err(e) => assert_eq!(e.code, 5, "抢占下合法创建应 ACCESS_DENIED(5): {e}"),
        Ok(_) => panic!("名称被抢占时 FIRST-instance 创建必须失败——防护失效"),
    }
    drop(attacker);
}

/// §4-4 PIPE_REJECT_REMOTE_CLIENTS：置位后本地连接与字节流全双工事务
/// 保持可用（单机无法模拟远程端——远程拒绝语义由标志位本身与 Windows
/// 文档保证；本地功能性回归即本测试断言面）。
#[test]
fn reject_remote_clients_flag_keeps_local_path_functional() {
    let name = test_name("reject-remote");
    let sid = own_sid();
    let sddl = format!("D:P(A;;GRGW;;;{sid})");
    let server = ffi::create_named_pipe_w(
        &name,
        DUPLEX, // 同步句柄（无 OVERLAPPED）——纯 std I/O 层次
        REJECT_REMOTE,
        1,
        4096,
        4096,
        Some(&sddl),
    )
    .unwrap_or_else(|e| panic!("create: {e}"));
    let mut server_file = std::fs::File::from(server);
    let mut client = try_open(&name, true, true).unwrap_or_else(|e| panic!("本地开被拒: {e}"));
    client
        .write_all(b"PING")
        .unwrap_or_else(|e| panic!("client write: {e}"));
    let mut buf = [0u8; 4];
    server_file
        .read_exact(&mut buf)
        .unwrap_or_else(|e| panic!("server read: {e}"));
    assert_eq!(&buf, b"PING");
    server_file
        .write_all(b"PONG")
        .unwrap_or_else(|e| panic!("server write: {e}"));
    client
        .read_exact(&mut buf)
        .unwrap_or_else(|e| panic!("client read: {e}"));
    assert_eq!(&buf, b"PONG");
}

/// §4-5 未授权 SID：DACL 仅授予 LocalService（S-1-5-19）或伪造的服务 SID
/// 时，本进程（当前用户）一切访问被拒——真实 OS 访问检查。
/// 跨用户（其他 Windows 用户）负向测试延后至 M1-T6（用户裁定，见 decision.md）。
#[test]
fn unauthorized_sid_dacls_deny_local_client() {
    for (label, sddl) in [
        ("LocalService-only", "D:P(A;;GRGW;;;S-1-5-19)".to_string()),
        (
            "fabricated-service-sid",
            "D:P(A;;GRGW;;;S-1-5-80-1000001-2000002-3000003-4000004-5000005)".to_string(),
        ),
    ] {
        let name = test_name(&format!("deny-{}", label.len()));
        let server = create(&name, DUPLEX, &sddl, 1, false);
        match try_open(&name, true, true) {
            Err(e) => assert!(denied(&e), "{label}: 当前用户必须被拒: {e}"),
            Ok(_) => panic!("{label}: 当前用户必须被拒——却被授予"),
        }
        match try_open(&name, true, false) {
            Err(e) => assert!(denied(&e), "{label}: 只读也必须被拒: {e}"),
            Ok(_) => panic!("{label}: 只读也必须被拒——却被授予"),
        }
        drop(server);
    }
}
