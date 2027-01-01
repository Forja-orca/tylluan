//! # Guild Registry Module
//!
//! Manages the lifecycle of Python guild subprocesses:
//! - **Spawn**: Launch Python guilds as child processes communicating via MCP stdio
//! - **Proxy**: Forward MCP `list_tools` and `call_tool` to the appropriate guild
//! - **Lifecycle**: Auto-unload guilds after inactivity timeout

pub mod capability_registry;
pub mod sandbox_args;
pub mod tool_integrity;
pub mod tools;
pub mod guild_process;
pub mod outputs;
pub mod supervisor;
pub mod lifecycle;
pub mod actor;
mod call_limits;
pub mod proxy;
pub mod service_manager;
pub mod guild_list;
#[cfg(test)]
mod load_tests;
