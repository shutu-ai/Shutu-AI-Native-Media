//! 物理摄像头采集授权状态机（M1-T7，任务书 §3.6；基线 v1.1 §9 条款 5）。
//!
//! 最小权限状态集：`Unauthorized / Authorized / Active / Revoked / Unavailable`。
//! 与 Session/Track 状态机解耦但语义兼容：本机只回答「物理采集是否被允许，
//! 当前是否在采集，设备是否可用」；会话生命周期仍由 session.rs 承载。
//!
//! 转移规则（非法转移返回错误，绝不静默）：
//! - `grant`：Unauthorized/Revoked → Authorized（授权或重新授权）。
//! - `revoke`：Authorized/Active → Revoked（撤销 → 立即停止采集语义由宿主执行）。
//! - `activate`：Authorized → Active（开始采集；仅显式调用，不自动激活）。
//! - `deactivate`：Active → Authorized（正常停止采集，授权保留）。
//! - `device_lost`：Authorized/Active → Unavailable（设备拔出/故障）。
//! - `device_restored`：Unavailable → Authorized（设备恢复且权限有效——恢复到
//!   「可采集」态；重新进入 Active 须宿主按授权策略显式 `activate`，不自动复活）。

/// 采集授权状态（最小集，任务书 §3.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureAuthState {
    /// 未授权：物理采集被拒绝。
    Unauthorized,
    /// 已授权：允许按需开始采集。
    Authorized,
    /// 采集中。
    Active,
    /// 已撤销：立即停止采集语义；重新授权方可恢复。
    Revoked,
    /// 设备不可用：拔出/故障；恢复后回到 Authorized（若授权仍有效）。
    Unavailable,
}

/// 非法转移（消息即诊断；不 panic）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthError(pub String);

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for AuthError {}

/// 授权状态机（单摄像头；宿主持有并驱动）。
#[derive(Debug)]
pub struct CaptureAuthMachine {
    state: CaptureAuthState,
}

impl CaptureAuthMachine {
    /// 初始 = 未授权（最小权限起点；采集真实摄像头必须显式授权）。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: CaptureAuthState::Unauthorized,
        }
    }

    /// 当前状态。
    #[must_use]
    pub const fn state(&self) -> CaptureAuthState {
        self.state
    }

    fn set(&mut self, next: CaptureAuthState) -> CaptureAuthState {
        self.state = next;
        next
    }

    /// 授权 / 重新授权：Unauthorized|Revoked → Authorized。
    ///
    /// # Errors
    /// 已处于 Authorized/Active（重复授权）或 Unavailable（设备不在，先恢复）。
    pub fn grant(&mut self) -> Result<CaptureAuthState, AuthError> {
        match self.state {
            CaptureAuthState::Unauthorized | CaptureAuthState::Revoked => {
                Ok(self.set(CaptureAuthState::Authorized))
            }
            other => Err(AuthError(format!(
                "grant 非法于 {other:?}（已授权或设备不可用）"
            ))),
        }
    }

    /// 撤销：Authorized|Active|Unavailable → Revoked（宿主随即停止采集并清退
    /// 物理帧）。Unavailable 下撤销 = 撤销已有授权（看门狗 device_lost 之后
    /// 仍可撤销）——撤销后 device_restored 被拒，禁止设备恢复自动重获采集。
    ///
    /// # Errors
    /// Unauthorized（无授权可撤）或 Revoked（重复撤销）。
    pub fn revoke(&mut self) -> Result<CaptureAuthState, AuthError> {
        match self.state {
            CaptureAuthState::Authorized
            | CaptureAuthState::Active
            | CaptureAuthState::Unavailable => Ok(self.set(CaptureAuthState::Revoked)),
            other => Err(AuthError(format!("revoke 非法于 {other:?}（无有效授权）"))),
        }
    }

    /// 开始采集：Authorized → Active。
    ///
    /// # Errors
    /// 非 Authorized 状态（未授权/已撤销/已在采集/设备不可用）。
    pub fn activate(&mut self) -> Result<CaptureAuthState, AuthError> {
        match self.state {
            CaptureAuthState::Authorized => Ok(self.set(CaptureAuthState::Active)),
            other => Err(AuthError(format!("activate 非法于 {other:?}（须先授权）"))),
        }
    }

    /// 停止采集：Active → Authorized（授权保留）。
    ///
    /// # Errors
    /// 非 Active 状态。
    pub fn deactivate(&mut self) -> Result<CaptureAuthState, AuthError> {
        match self.state {
            CaptureAuthState::Active => Ok(self.set(CaptureAuthState::Authorized)),
            other => Err(AuthError(format!(
                "deactivate 非法于 {other:?}（未在采集）"
            ))),
        }
    }

    /// 设备丢失：Authorized|Active → Unavailable。
    ///
    /// # Errors
    /// 未持授权（Unauthorized/Revoked）或已处于 Unavailable。
    pub fn device_lost(&mut self) -> Result<CaptureAuthState, AuthError> {
        match self.state {
            CaptureAuthState::Authorized | CaptureAuthState::Active => {
                Ok(self.set(CaptureAuthState::Unavailable))
            }
            other => Err(AuthError(format!(
                "device_lost 非法于 {other:?}（无授权会话）"
            ))),
        }
    }

    /// 设备恢复：Unavailable → Authorized（重新激活须显式 `activate`）。
    ///
    /// # Errors
    /// 非 Unavailable 状态。
    pub fn device_restored(&mut self) -> Result<CaptureAuthState, AuthError> {
        match self.state {
            CaptureAuthState::Unavailable => Ok(self.set(CaptureAuthState::Authorized)),
            other => Err(AuthError(format!("device_restored 非法于 {other:?}"))),
        }
    }
}

impl Default for CaptureAuthMachine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{AuthError, CaptureAuthMachine, CaptureAuthState};

    /// 全部合法路径走通（含恢复后不自动复活的策略断言）。
    #[test]
    fn legal_full_lifecycle() {
        let mut m = CaptureAuthMachine::new();
        assert_eq!(m.state(), CaptureAuthState::Unauthorized);

        // 授权 → 激活 → 停用（授权保留）→ 再激活。
        assert_eq!(m.grant(), Ok(CaptureAuthState::Authorized));
        assert_eq!(m.activate(), Ok(CaptureAuthState::Active));
        assert_eq!(m.deactivate(), Ok(CaptureAuthState::Authorized));
        assert_eq!(m.activate(), Ok(CaptureAuthState::Active));

        // 撤销 → 重新授权 → 激活。
        assert_eq!(m.revoke(), Ok(CaptureAuthState::Revoked));
        assert_eq!(m.grant(), Ok(CaptureAuthState::Authorized));
        assert_eq!(m.activate(), Ok(CaptureAuthState::Active));

        // 设备丢失 → 恢复（回到 Authorized，不自动复活采集）→ 显式激活。
        assert_eq!(m.device_lost(), Ok(CaptureAuthState::Unavailable));
        assert_eq!(m.device_restored(), Ok(CaptureAuthState::Authorized));
        assert_eq!(m.activate(), Ok(CaptureAuthState::Active));
    }

    /// 非法转移全部被拒（零静默）。
    #[test]
    fn illegal_transitions_rejected() {
        let mut m = CaptureAuthMachine::new();
        assert!(m.activate().is_err(), "未授权不可激活");
        assert!(m.revoke().is_err(), "未授权不可撤销");
        assert!(m.deactivate().is_err(), "未激活不可停用");
        assert!(m.device_lost().is_err(), "未授权无设备会话可丢失");
        assert!(m.device_restored().is_err(), "未不可用不可恢复");

        // Authorized 态的非法项。
        let _ = m.grant();
        assert!(m.grant().is_err(), "重复授权非法");
        assert!(m.device_restored().is_err());
        assert_eq!(m.device_lost(), Ok(CaptureAuthState::Unavailable));
        assert!(m.device_lost().is_err(), "重复丢失非法");

        // Revoked 态的非法项。
        let _ = m.device_restored();
        assert_eq!(m.state(), CaptureAuthState::Authorized);
        let _ = m.revoke();
        assert!(m.revoke().is_err(), "重复撤销非法");
        assert!(m.device_lost().is_err(), "Revoked 无采集会话");
        assert!(m.deactivate().is_err());
    }

    /// 撤销即离场：Active → Revoked 后必须显式 grant + activate 才能恢复采集
    /// （权限撤销立即停止采集语义的状态基座）。
    #[test]
    fn revoke_stops_capture_until_regrant() {
        let mut m = CaptureAuthMachine::new();
        let _ = m.grant();
        assert_eq!(m.activate(), Ok(CaptureAuthState::Active));
        assert_eq!(m.revoke(), Ok(CaptureAuthState::Revoked));
        assert!(m.activate().is_err(), "撤销后不得直接激活");
        assert_eq!(m.grant(), Ok(CaptureAuthState::Authorized));
        assert_eq!(m.activate(), Ok(CaptureAuthState::Active));
    }

    /// T1.1-1/2（任务书）：Unavailable（看门狗 device_lost）下撤销有效；
    /// 撤销后设备恢复**不得**回到 Authorized（禁止自动重获采集权限）——
    /// 恢复调用被拒，设备可采集态须显式 grant 重建。
    #[test]
    fn unavailable_revoke_blocks_auto_restore() {
        let mut m = CaptureAuthMachine::new();
        let _ = m.grant();
        let _ = m.activate();
        assert_eq!(m.device_lost(), Ok(CaptureAuthState::Unavailable));
        // Unavailable 下撤销：必须有效（撤销已有授权）。
        assert_eq!(m.revoke(), Ok(CaptureAuthState::Revoked));
        // 设备恢复被拒（已撤销——恢复语义不再适用）。
        assert!(
            m.device_restored().is_err(),
            "撤销后 device_restored 必须非法"
        );
        assert!(m.activate().is_err(), "撤销后禁止自动重获采集");
        // 重新授权后才允许恢复采集。
        assert_eq!(m.grant(), Ok(CaptureAuthState::Authorized));
        assert_eq!(m.activate(), Ok(CaptureAuthState::Active));
    }

    /// AuthError 文案含状态诊断（消息即诊断；Display 不 panic）。
    #[test]
    fn auth_error_display_mentions_state() {
        let mut m = CaptureAuthMachine::new();
        let AuthError(msg) = match m.revoke() {
            Err(e) => e,
            Ok(s) => panic!("revoke 应失败，实际得到 {s:?}"),
        };
        assert!(msg.contains("revoke"), "msg={msg}");
        assert!(!msg.is_empty());
    }
}
