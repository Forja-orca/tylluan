//! `tylluan_sandbox`: a throwaway microVM for one command (roadmap 3ter).
//!
//! The kernel drives the external `msb` program (microsandbox). Nothing here
//! ever runs the requested command on the host: without a usable `msb` the
//! call fails.
//!
//! CLI syntax taken from the upstream reference and sources at the pinned tag
//! (`docs.microsandbox.dev/cli/sandbox-commands`, `crates/cli` at v0.8.7).

pub mod private_dir;
pub mod runner;
pub mod service;
pub mod tool;
pub mod workspace;

#[cfg(test)]
mod tests;

/// Only this `msb` release is accepted: flags change between releases and a
/// silently ignored limit would be worse than no sandbox.
pub const PINNED_VERSION: &str = "0.8.7";
pub const DEFAULT_IMAGE: &str = "python";
pub const DEFAULT_CPUS: u8 = 2;
pub const DEFAULT_MEMORY_MB: u32 = 4096;
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// Per stream (stdout, stderr).
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Where the working copy is mounted inside the guest.
pub const GUEST_DIR: &str = "/workspace";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SandboxError {
    #[error(
        "SANDBOX_UNAVAILABLE: {0}. Nothing was executed: tylluan_sandbox never falls back to the host."
    )]
    Unavailable(String),
    #[error("SANDBOX_DENIED: {0}")]
    Denied(String),
    #[error("SANDBOX_ERROR: {0}")]
    Failed(String),
}

/// `msb create` for one throwaway machine. `mount` is a staging directory the
/// kernel owns, never a directory the caller named.
pub fn create_args(
    name: &str,
    image: &str,
    mount: &str,
    network: bool,
    max_duration_secs: u64,
) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "create".into(),
        "--name".into(),
        name.into(),
        "--quiet".into(),
        "--cpus".into(),
        DEFAULT_CPUS.to_string(),
        "--memory".into(),
        format!("{DEFAULT_MEMORY_MB}M"),
        "--max-duration".into(),
        format!("{max_duration_secs}s"),
        "--mount-dir".into(),
        format!("{mount}:{GUEST_DIR}"),
        "--workdir".into(),
        GUEST_DIR.into(),
    ];
    if !network {
        a.push("--no-net".into());
    }
    a.push(image.into());
    a
}

pub fn exec_args(name: &str, command: &str, timeout_secs: u64) -> Vec<String> {
    vec![
        "exec".into(),
        "--no-tty".into(),
        "--no-stdin".into(),
        "--quiet".into(),
        "--timeout".into(),
        format!("{timeout_secs}s"),
        name.into(),
        "--".into(),
        "sh".into(),
        "-c".into(),
        command.into(),
    ]
}

pub fn remove_args(name: &str) -> Vec<String> {
    vec!["rm".into(), "--force".into(), "--quiet".into(), name.into()]
}

/// An image is a registry reference. `msb` also accepts a host directory or
/// disk image in that position, which would expose host files to the guest.
pub fn validate_image(image: &str) -> Result<(), SandboxError> {
    let bytes = image.as_bytes();
    let ok = !image.is_empty()
        && image.len() <= 200
        && bytes[0].is_ascii_alphanumeric()
        && !(bytes.len() > 1 && bytes[1] == b':' && image[2..].starts_with('/'))
        && !image.contains("..")
        && image
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:@".contains(&b))
        && !std::path::Path::new(image).exists();
    if ok {
        Ok(())
    } else {
        Err(SandboxError::Denied(format!(
            "'{image}' is not a registry image reference"
        )))
    }
}
