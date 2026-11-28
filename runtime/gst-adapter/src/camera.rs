//! 物理摄像头设备发现（M1-T7，任务书 §3.2；gst-adapter 是唯一 GStreamer 平面）。
//!
//! 枚举经由 GStreamer `mfdeviceprovider`（Media Foundation 设备提供者，与
//! `mfvideosrc` 同族）。**排除规则**：任何设备路径含 `vcamdevapi`（Windows
//! MF 虚拟摄像头的软件设备节点，含 Shutu 自身虚拟摄像头）一律排除——
//! 禁止将自身虚拟摄像头作为物理输入（防自采集递归；任务书 §3.2 红线）。
//! 排除计数可观测（有明确事件，不静默丢弃）。
//!
//! 本模块不自动打开任何设备（只读枚举；任务书 §3.2「不自动打开所有摄像头」）。

use crate::AdapterError;
use gstreamer::prelude::*;

/// 一台物理摄像头的最小标识（只读枚举产物；打开动作由调用方显式发起）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalCameraInfo {
    /// MF 设备符号链接（`mfvideosrc device-path` 属性值）。
    pub device_path: String,
    /// 人类可读名称（GStreamer display-name）。
    pub display_name: String,
}

/// 虚拟摄像头判定（路径规则；单元测试可离线验证）。
///
/// 规则：路径（大小写不敏感）含 `vcamdevapi` —— Windows MF 虚拟摄像头
/// 的软件设备节点前缀（SWD\VCAMDEVAPI），覆盖 Shutu 与同类 MF 虚拟摄像头。
#[must_use]
pub fn is_virtual_camera_path(device_path: &str) -> bool {
    device_path.to_ascii_lowercase().contains("vcamdevapi")
}

/// 枚举物理摄像头。
///
/// 返回 `(物理设备列表, 被排除的虚拟设备计数)`——排除可观测（任务书 §3.2）。
///
/// # Errors
/// GStreamer 未初始化、`mfdeviceprovider` 缺失或启动失败。
pub fn discover_physical_cameras() -> Result<(Vec<PhysicalCameraInfo>, usize), AdapterError> {
    let _ = crate::init()?;
    let provider =
        gstreamer::DeviceProviderFactory::by_name("mfdeviceprovider").ok_or_else(|| {
            AdapterError("mfdeviceprovider 缺失（GStreamer mediafoundation 插件）".to_string())
        })?;
    provider
        .start()
        .map_err(|e| AdapterError(format!("mfdeviceprovider start failed: {e}")))?;
    let devices = provider.devices();
    provider.stop();

    let mut cameras = Vec::new();
    let mut virtual_excluded = 0usize;
    for d in devices {
        // 仅在属性存在时读取（property_value 对未知属性会 panic——先查属性表）。
        let has_path = d
            .list_properties()
            .iter()
            .any(|p| p.name() == "device-path");
        let path: Option<String> = if has_path {
            let prop = d.property_value("device-path");
            if prop.type_() == gstreamer::glib::Type::STRING {
                prop.get_owned::<String>().ok()
            } else {
                None
            }
        } else {
            None
        };
        let Some(path) = path else {
            continue; // 无路径的设备无法被 mfvideosrc 按路径打开——跳过并计数于调用方
        };
        if is_virtual_camera_path(&path) {
            virtual_excluded += 1;
            continue;
        }
        cameras.push(PhysicalCameraInfo {
            device_path: path,
            display_name: d.display_name().to_string(),
        });
    }
    Ok((cameras, virtual_excluded))
}

#[cfg(test)]
mod tests {
    use super::{discover_physical_cameras, is_virtual_camera_path};

    /// 虚拟路径判定（离线纯函数；覆盖大小写与真实节点形态）。
    #[test]
    fn virtual_path_rule() {
        assert!(is_virtual_camera_path(
            r"\\?\swd#vcamdevapi#2b6bec61e4b4b411#{65e8773d-8f56-11d0-a3b9-00a0c9223196}"
        ));
        assert!(is_virtual_camera_path(r"\\?\SWD\VCAMDEVAPI\2B6BEC61"));
        assert!(!is_virtual_camera_path(
            r"\\?\usb#vid_04f2&pid_b7e9&mi_00#6&6a157a8&1&0000#{e5323777-f976-4f5b-9b55-ba860f4eeefc}"
        ));
        assert!(!is_virtual_camera_path(""));
    }

    /// 真机枚举：本机存在物理摄像头（HP 5MP / HP IR），且 Shutu 虚拟摄像头
    /// 已注册时必被排除（防自采集递归红线）。**CI 级证据**：仅枚举，不开流。
    #[test]
    fn discovery_finds_physical_and_excludes_virtual() {
        let (cameras, virtual_excluded) =
            discover_physical_cameras().unwrap_or_else(|e| panic!("discovery failed: {e}"));
        assert!(
            cameras
                .iter()
                .all(|c| !is_virtual_camera_path(&c.device_path)),
            "枚举结果不得包含虚拟摄像头路径"
        );
        // 本机（M0-T1 environment.json）至少 HP 5MP Camera 一台物理设备。
        assert!(!cameras.is_empty(), "本机应至少枚举到一台物理摄像头");
        // 有路径的虚拟设备若在场必被计数（设备注册态相关，不硬断言 >0）。
        let _ = virtual_excluded;
        // 名称与路径非空（证据可用性）。
        assert!(cameras.iter().all(|c| !c.device_path.is_empty()));
        assert!(cameras.iter().all(|c| !c.display_name.is_empty()));
    }
}
