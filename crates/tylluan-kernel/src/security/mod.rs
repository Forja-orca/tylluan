//! # Security Module
//!
//! Implements the three security primitives from TylluanMCP v2, rewritten in Rust:
//! 1. **ExecutionGuard** — Channel-based tool access gating
//! 2. **RateLimiter** — Sliding-window per-session rate limiting
//! 3. **CircuitBreaker** — Error cascade prevention state machine

pub mod guard;
pub mod rate_limiter;
pub mod limits;
pub mod circuit_breaker;
pub mod grants;
pub mod guardian;
pub mod guardian_watch;
pub mod cedar_guardian;
pub mod hooks;
pub mod coherence_gate;
pub mod poison_patterns;
pub mod injection_classifier;
pub mod agents_contract;
pub mod dispatch_subscriber;
pub mod dispatch_queue;
pub mod dispatch_executor;
pub mod friction_log;
pub mod llm_examples;
pub mod write_gate;
pub mod sentinel;
pub mod encoding;
pub mod grammar_judge;
pub mod deterministic_judge;
pub mod judge_telemetry;
pub mod trust;
pub mod path_confine;
pub mod guild_credential;
pub mod secret_vault;
pub mod provider_secrets;
pub mod redaction;
pub mod defense_shell;
pub mod defense_webhook;
pub mod identity;
pub mod minor_mode;

#[cfg(test)]
mod integration_tests;

#[cfg(test)]
mod data_dir_follows_env_tests;
