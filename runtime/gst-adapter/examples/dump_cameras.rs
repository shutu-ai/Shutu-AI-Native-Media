//! 设备枚举取证示例（M1-T7）：打印物理摄像头枚举结果与虚拟排除计数。
//! 只读枚举，不开流、不采集（任务书 §3.2）。

fn main() {
    match gst_adapter::discover_physical_cameras() {
        Ok((cameras, excluded)) => {
            println!("physical_cameras={}", cameras.len());
            println!("virtual_excluded={excluded}");
            for c in &cameras {
                println!("  - {} | {}", c.display_name, c.device_path);
            }
        }
        Err(e) => {
            eprintln!("discovery error: {e}");
            std::process::exit(1);
        }
    }
}
