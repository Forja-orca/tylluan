//! ExecutionGuard — Channel-aware tool access gating.
//!
//! Security policy:
//! - Trusted channels (stdio, sse, cli, local): full access to all tools
//! - Untrusted channels (http without auth, unknown): blocked from dangerous tools
//!
//! Dangerous tools are those that can modify the filesystem, execute commands,
//! or manage containers.
//!
//! HITL (Human-In-The-Loop) lives in grants.rs — this module only gates
//! by channel trust level, no human-in-the-loop decision is made here.

use tylluan_common::types::Channel;
use crate::registry::tools::RiskLevel;
use subtle::ConstantTimeEq;

/// Result of an execution guard check.
#[derive(Debug)]
pub struct GuardResult {
    pub allowed: bool,
    pub reason: Option<String>,
}

pub struct ExecutionGuard;

impl ExecutionGuard {
    /// Check whether a tool call is permitted from a given channel.
    /// Uses RiskLevel from Tool Registry as single source of truth.
    /// High-risk tools are blocked on untrusted channels; medium-risk warns.
    /// HITL approval lives in grants.rs, not here.
    pub fn check(tool_name: &str, channel: &Channel, risk_level: &RiskLevel) -> GuardResult {
        let is_trusted = channel.is_trusted();
        
        // High risk tools are BLOCKED on untrusted channels
        if *risk_level == RiskLevel::High && !is_trusted {
            tracing::warn!("🚫 BLOCKED: Tool '{}' (High risk) from untrusted channel '{}'", tool_name, channel);
            return GuardResult {
                allowed: false,
                reason: Some("Security: High-risk tools are blocked on anonymous/untrusted channels.".to_string()),
            };
        }

        // Medium risk: warn but allow
        if *risk_level == RiskLevel::Medium && !is_trusted {
            tracing::warn!("⚠️ Medium risk tool '{}' from untrusted channel", tool_name);
        }

        GuardResult {
            allowed: true,
            reason: None,
        }
    }

    /// Constant-time token comparison to prevent timing attacks.
    pub fn secure_compare(token: &str, expected: &str) -> bool {
        token.as_bytes().ct_eq(expected.as_bytes()).into()
    }
}

/// SEG-PUENTE (T6527, opción A): el bridge WSL crea un portproxy con
/// `listenaddress=0.0.0.0` (tunnel/mod.rs), así que queda expuesto en todas las
/// interfaces igual que `host = "0.0.0.0"`. La guarda de arranque trata el túnel
/// igual que el host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootGuard {
    Allow,
    /// Rechaza el arranque (exit(1)) salvo override explícito.
    Refuse,
    /// Arranca pero deja rastro: TYLLUAN_ALLOW_INSECURE=1 con túnel expuesto.
    Warn,
}

/// ¿El túnel dejará un puerto escuchando en 0.0.0.0?
pub fn tunnel_bridge_exposed(tunnel: &crate::config::TunnelConfig) -> bool {
    tunnel.enabled && tunnel.wsl_bridge
}

/// Decisión de la guarda de arranque para el túnel WSL (lógica pura, testeable).
/// Con `enabled = false` (config actual de producción) siempre es Allow.
pub fn tunnel_guard_decision(
    tunnel: &crate::config::TunnelConfig,
    dev_mode: bool,
    no_token: bool,
    has_override: bool,
) -> BootGuard {
    if !tunnel_bridge_exposed(tunnel) {
        return BootGuard::Allow;
    }
    if dev_mode || no_token {
        if has_override { BootGuard::Warn } else { BootGuard::Refuse }
    } else {
        BootGuard::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TunnelConfig;

    fn tunnel(enabled: bool, wsl_bridge: bool) -> TunnelConfig {
        TunnelConfig { enabled, wsl_bridge, ..Default::default() }
    }

    #[test]
    fn seg_puente_prod_config_enabled_false_is_allow_even_in_dev() {
        // Config real de producción: [tunnel] enabled=false, wsl_bridge=true.
        assert_eq!(tunnel_guard_decision(&tunnel(false, true), true, true, false), BootGuard::Allow);
        assert_eq!(tunnel_guard_decision(&tunnel(false, false), true, true, false), BootGuard::Allow);
    }

    #[test]
    fn seg_puente_bridge_active_dev_mode_no_token_refused() {
        assert_eq!(tunnel_guard_decision(&tunnel(true, true), true, true, false), BootGuard::Refuse);
    }

    #[test]
    fn seg_puente_bridge_active_no_token_even_without_dev_refused() {
        assert_eq!(tunnel_guard_decision(&tunnel(true, true), false, true, false), BootGuard::Refuse);
    }

    #[test]
    fn seg_puente_bridge_active_dev_mode_override_warns() {
        assert_eq!(tunnel_guard_decision(&tunnel(true, true), true, true, true), BootGuard::Warn);
        assert_eq!(tunnel_guard_decision(&tunnel(true, true), false, true, true), BootGuard::Warn);
    }

    #[test]
    fn seg_puente_bridge_active_with_token_and_no_dev_allows() {
        assert_eq!(tunnel_guard_decision(&tunnel(true, true), false, false, false), BootGuard::Allow);
    }

    #[test]
    fn seg_puente_enabled_but_wsl_bridge_off_is_allow() {
        // Sin wsl_bridge no se crea el portproxy 0.0.0.0.
        assert!(!tunnel_bridge_exposed(&tunnel(true, false)));
        assert_eq!(tunnel_guard_decision(&tunnel(true, false), true, true, false), BootGuard::Allow);
    }


    #[test]
    fn test_high_risk_blocked_on_untrusted() {
        let result = ExecutionGuard::check("bash_execute", &Channel::Http { authenticated: false }, &RiskLevel::High);
        assert!(!result.allowed);
    }

    #[test]
    fn test_high_risk_allows_on_trusted() {
        let result = ExecutionGuard::check("bash_execute", &Channel::Stdio, &RiskLevel::High);
        assert!(result.allowed);
    }

    #[test]
    fn test_low_risk_allows() {
        let result = ExecutionGuard::check("memory_search", &Channel::Http { authenticated: false }, &RiskLevel::Low);
        assert!(result.allowed);
    }
}
