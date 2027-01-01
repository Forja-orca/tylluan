//! Running the `msb` program with a bounded time and a bounded output.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};

/// Host variables `msb` needs to find its home and talk to the hypervisor.
/// Everything else (tokens, keys, kernel settings) stays out of its process.
const HOST_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "COMSPEC",
    "TEMP",
    "TMP",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "MSB_HOME",
    "MSB_PATH",
];

#[derive(Debug, Default, Clone)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
}

impl Output {
    pub fn ok(&self) -> bool {
        !self.timed_out && self.code == Some(0)
    }
}

// async_trait adds `#[must_use]` to a method that already returns a `Result`.
#[allow(clippy::double_must_use)]
#[async_trait::async_trait]
pub trait MsbRunner: Send + Sync {
    async fn run(&self, args: &[String], limit: Duration, cap: usize) -> std::io::Result<Output>;
}

/// The real program. `msb` is looked up on every call so that installing it
/// does not need a kernel restart.
pub struct ProcessRunner {
    pub program: Option<PathBuf>,
}

pub fn locate_msb() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("TYLLUAN_MSB").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p)).filter(|p| p.is_file());
    }
    let file = if cfg!(windows) { "msb.exe" } else { "msb" };
    let in_home = dirs::home_dir().map(|h| h.join(".microsandbox").join("bin").join(file));
    in_home.filter(|p| p.is_file()).or_else(|| {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|d| d.join(file))
            .find(|p| p.is_absolute() && p.is_file())
    })
}

/// Keeps the first `cap` bytes and drains the rest so the child never blocks.
async fn read_capped(mut pipe: impl AsyncRead + Unpin, cap: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => return (kept, truncated),
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..n.min(room)]);
                truncated |= n > room;
            }
        }
    }
}

pub async fn run_program(
    program: &Path,
    args: &[String],
    limit: Duration,
    cap: usize,
) -> std::io::Result<Output> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(
            HOST_ENV
                .iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (*k, v))),
        )
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(std::io::Error::other("child pipes unavailable"));
    };
    let out = tokio::spawn(read_capped(out, cap));
    let err = tokio::spawn(read_capped(err, cap));
    let (code, timed_out) = match tokio::time::timeout(limit, child.wait()).await {
        Ok(status) => (status?.code(), false),
        Err(_) => {
            let _ = child.kill().await;
            (None, true)
        }
    };
    // A grandchild may keep the pipe open after the child is gone.
    let grace = Duration::from_secs(2);
    let mut result = Output {
        code,
        timed_out,
        ..Output::default()
    };
    if let Ok(Ok((bytes, cut))) = tokio::time::timeout(grace, out).await {
        result.stdout = String::from_utf8_lossy(&bytes).into_owned();
        result.truncated |= cut;
    }
    if let Ok(Ok((bytes, cut))) = tokio::time::timeout(grace, err).await {
        result.stderr = String::from_utf8_lossy(&bytes).into_owned();
        result.truncated |= cut;
    }
    Ok(result)
}

#[async_trait::async_trait]
impl MsbRunner for ProcessRunner {
    async fn run(&self, args: &[String], limit: Duration, cap: usize) -> std::io::Result<Output> {
        let program = self.program.clone().or_else(locate_msb).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "program 'msb' not found")
        })?;
        run_program(&program, args, limit, cap).await
    }
}
