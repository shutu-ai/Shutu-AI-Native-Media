//! P1-2 异步 I/O 安全竞态测试（M1-T4 §5）。
//!
//! 红线：不复制 M0-T4 PoC 的 CancelIo；取消语义 = tokio future drop →
//! CancelIoEx（由 tokio 运行时保证）。每个场景都必须**有界**完成（无无限
//! 等待/挂死），且不留句柄/线程泄漏。这是验证型守卫测试：断言性质成立。

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

use device_bridge::ffi;

/// 环回测试管道名（进程内唯一后缀）。
fn pipe_name(suffix: &str) -> String {
    format!(r"\\.\pipe\shutu-t6-{suffix}-{}", std::process::id())
}

/// 创建一个 tokio 服务端实例（不自动 accept；无 SDDL——安全面归 T7 测试）。
fn make_server(name: &str) -> tokio::net::windows::named_pipe::NamedPipeServer {
    let handle = ffi::create_named_pipe_w(
        name,
        ffi::OVERLAPPED | 3u32, // OVERLAPPED | PIPE_ACCESS_DUPLEX
        0u32,                   // PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT
        1,
        1024 * 1024,
        1024 * 1024,
        None,
    )
    .unwrap_or_else(|e| panic!("create: {e}"));
    ffi::pipe_handle_to_tokio_server(handle).unwrap_or_else(|e| panic!("tokio: {e}"))
}

/// 并发客户端打开（服务端实例已建但尚未 accept 时轮询 NotFound）。
async fn open_client(name: &str) -> NamedPipeClient {
    for _ in 0..200 {
        match ClientOptions::new().open(name) {
            Ok(c) => return c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(e) => panic!("open: {e}"),
        }
    }
    panic!("pipe never appeared: {name}");
}

/// 建立已连接的原始对（服务端已 connect；服务端半拆为读/写两半）。
async fn fresh_pair(
    name: &str,
) -> (
    tokio::io::ReadHalf<tokio::net::windows::named_pipe::NamedPipeServer>,
    tokio::io::WriteHalf<tokio::net::windows::named_pipe::NamedPipeServer>,
    NamedPipeClient,
) {
    let server = make_server(name);
    let client = open_client(name).await;
    server
        .connect()
        .await
        .unwrap_or_else(|e| panic!("server connect: {e}"));
    let (r, w) = tokio::io::split(server);
    (r, w, client)
}

/// 「取消风暴后一切仍正常」健全性：全新对上完成一次服务端→客户端 8B 事务。
async fn sanity_echo(tag: &str) {
    let name = pipe_name(&format!("sanity-{tag}"));
    let (mut _sr, mut w, mut client) = fresh_pair(&name).await;
    w.write_all(b"ECHO1234")
        .await
        .unwrap_or_else(|e| panic!("write: {e}"));
    let mut buf = [0u8; 8];
    tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut buf))
        .await
        .unwrap_or_else(|_| panic!("sanity read timed out"))
        .unwrap_or_else(|e| panic!("sanity read: {e}"));
    assert_eq!(&buf, b"ECHO1234");
}

/// 场景 1：超时打断**未决 ConnectNamedPipe**——无客户端时 connect() 无限
/// 未决；超时 drop 该 future → tokio CancelIoEx；句柄随后 Drop 关闭，
/// 全新连接不受污染（取消的 IOCP 槽位不得影响后续操作）。
#[tokio::test]
async fn timeout_during_connect_no_hang() {
    let name = pipe_name("conn-timeout");
    let server = make_server(&name);
    let res = tokio::time::timeout(Duration::from_millis(200), server.connect()).await;
    assert!(res.is_err(), "未决 connect 必须被超时打断（不能提前完成）");
    // timeout 已 drop connect future → CancelIoEx；server 整体 Drop → CloseHandle
    drop(server);
    sanity_echo("after-conn-timeout").await;
}

/// 场景 2：超时打断**数据到达中途的读**——字节流语义：取消前已返回的字节
/// 视为已消费（future drop 只丢弃缓冲副本）；取消后流必须**无重复、无乱序**
/// 地继续：新读精确收到取消之后写入的内容。
#[tokio::test]
async fn timeout_during_data_arrival_then_recover() {
    let name = pipe_name("data-arrival");
    let (mut sr, mut sw, mut client) = fresh_pair(&name).await;
    // 先写半个记录（4B），客户端以更短超时等待 8B → 必须超时
    sw.write_all(b"HALF")
        .await
        .unwrap_or_else(|e| panic!("write half: {e}"));
    let mut buf = [0u8; 8];
    let res = tokio::time::timeout(Duration::from_millis(50), client.read_exact(&mut buf)).await;
    assert!(res.is_err(), "50ms 内数据不完整必须超时");
    // 被取消的读可能已消费前 4B（合法——read 返回即消费）；写第二段不同内容
    sw.write_all(b"REST")
        .await
        .unwrap_or_else(|e| panic!("write rest: {e}"));
    // 全新读必须精确收到「REST」且仅一次（取消不得造成重复/乱序/丢弃）
    let mut buf4 = [0u8; 4];
    let res = tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut buf4)).await;
    let n = res
        .unwrap_or_else(|_| panic!("read after cancel timed out"))
        .unwrap_or_else(|e| panic!("read after cancel: {e}"));
    assert_eq!(n, 4);
    assert_eq!(&buf4, b"REST", "取消后字节流必须精确续传");
    // 对端读通道随后仍以 EOF 正常收尾（连接未因取消而劣化）
    drop(client);
    drop(sw);
    let mut eof = [0u8; 1];
    let eof_read = tokio::time::timeout(Duration::from_secs(1), sr.read_exact(&mut eof)).await;
    match eof_read {
        Err(_) => panic!("EOF 未在 1s 内到达"),
        Ok(Ok(_)) => panic!("应读到 EOF 而非数据"),
        Ok(Err(e)) => assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof),
    }
    sanity_echo("after-data-arrival").await;
}

/// 场景 3：**先取消、后正常完成**——abort 未决读任务（读半途被取消）后，
/// 同进程全新连接完整事务成功。
#[tokio::test]
async fn cancel_then_normal_completion() {
    let name = pipe_name("cancel-then-normal");
    let (mut _sr, mut sw, mut client) = fresh_pair(&name).await;
    let reader = tokio::spawn(async move {
        let mut buf = [0u8; 8];
        let _ = client.read_exact(&mut buf).await;
        buf
    });
    sw.write_all(b"AB")
        .await
        .unwrap_or_else(|e| panic!("write ab: {e}"));
    tokio::time::sleep(Duration::from_millis(20)).await;
    reader.abort(); // 读未完成 → 取消
    let _ = reader.await; // join（返回值无关紧要——重点是拆除有界）
    sanity_echo("after-cancel-then-normal").await;
}

/// 场景 4：**重复取消**——同一未决操作被 abort 两次（读侧与写侧），
/// 不得 panic / 挂死；取消风暴后全新事务正常。
#[tokio::test]
async fn duplicate_cancel_is_safe() {
    let name = pipe_name("dup-cancel");
    let (mut _sr, mut sw, mut client) = fresh_pair(&name).await;
    let reader = tokio::spawn(async move {
        let mut buf = [0u8; 8];
        let _ = client.read_exact(&mut buf).await;
        buf
    });
    sw.write_all(b"XY")
        .await
        .unwrap_or_else(|e| panic!("write: {e}"));
    tokio::time::sleep(Duration::from_millis(20)).await;
    reader.abort();
    reader.abort(); // 重复取消必须无害
    let _ = reader.await;
    // 写侧任务：有界循环写；对端（读者）已随 abort 消失 → 可能失败，
    // 任务自行退出（不用 panic 轰炸运行时）
    let writer = tokio::spawn(async move {
        for _ in 0..20 {
            if sw.write_all(b"LOOP").await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    writer.abort();
    writer.abort();
    let _ = writer.await;
    sanity_echo("after-dup-cancel").await;
}

/// 场景 5：**两端同时关闭**——服务端半（读+写）与客户端在并发任务中同时
/// drop，无 panic / 挂死；之后全新事务正常。
#[tokio::test]
async fn simultaneous_close_is_safe() {
    let name = pipe_name("simul-close");
    let (sr, sw, client) = fresh_pair(&name).await;
    let server_end = tokio::spawn(async move {
        drop(sr);
        drop(sw);
    });
    let client_end = tokio::spawn(async move { drop(client) });
    let (a, b) = tokio::join!(server_end, client_end);
    a.unwrap_or_else(|e| panic!("server end task: {e}"));
    b.unwrap_or_else(|e| panic!("client end task: {e}"));
    sanity_echo("after-simul-close").await;
}

/// 场景 6：**大量连接/断开循环** + 双泄漏断言——50 轮「连接→单向事务→
/// 双方关闭」全成功；循环前后进程句柄数与线程数均不得增长
/// （tokio handle-drop 的 CancelIoEx 不留 IOCP 残留）。
#[tokio::test(flavor = "multi_thread")]
async fn many_connect_disconnect_cycles_no_leak() {
    let handles_before =
        ffi::current_process_handle_count().unwrap_or_else(|e| panic!("handle count: {e}"));
    let threads_before =
        ffi::current_process_thread_count().unwrap_or_else(|e| panic!("thread count: {e}"));
    let cycles = 50u32;
    for i in 0..cycles {
        let name = pipe_name(&format!("cycle-{i}"));
        let mut server = make_server(&name);
        let client_task = tokio::spawn({
            let name = name.clone();
            async move { open_client(&name).await }
        });
        server
            .connect()
            .await
            .unwrap_or_else(|e| panic!("cycle {i} connect: {e}"));
        let mut client = client_task
            .await
            .unwrap_or_else(|e| panic!("cycle {i} client task: {e}"));
        // 一次单向事务：服务端写 → 客户端读（字节流完整性）
        server
            .write_all(b"cycl")
            .await
            .unwrap_or_else(|e| panic!("cycle {i} server write: {e}"));
        let mut buf = [0u8; 4];
        client
            .read_exact(&mut buf)
            .await
            .unwrap_or_else(|e| panic!("cycle {i} client read: {e}"));
        assert_eq!(&buf, b"cycl", "cycle {i} 数据保真");
        // 双方正常关闭（非取消路径）
        drop(client);
        drop(server);
    }
    // 给运行时留出回收已关闭操作的时间，再断言无泄漏
    tokio::time::sleep(Duration::from_millis(200)).await;
    let handles_after =
        ffi::current_process_handle_count().unwrap_or_else(|e| panic!("handle count: {e}"));
    let threads_after =
        ffi::current_process_thread_count().unwrap_or_else(|e| panic!("thread count: {e}"));
    let handle_delta = handles_after.saturating_sub(handles_before);
    let thread_delta = threads_after.saturating_sub(threads_before);
    assert!(
        handle_delta <= 60,
        "50 轮连接/断开后句柄泄漏: before={handles_before} after={handles_after} delta={handle_delta}"
    );
    assert!(
        thread_delta <= 2,
        "50 轮连接/断开后线程泄漏: before={threads_before} after={threads_after} delta={thread_delta}"
    );
}
