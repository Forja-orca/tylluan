//! Machine life cycle: one machine per command, destroyed afterwards, with a
//! spare booted in advance (3t.3).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::runner::{MsbRunner, Output};
use super::workspace::{self, Change, Manifest};
use super::*;

/// Booting may include the first pull of the image.
const BOOT_LIMIT: Duration = Duration::from_secs(300);
const CONTROL_LIMIT: Duration = Duration::from_secs(30);
/// The machine dies by itself after this, even if the kernel disappears.
const SPARE_LIFE_SECS: u64 = 1800;
/// A spare older than this could expire in the middle of a command.
const SPARE_MAX_AGE: Duration = Duration::from_secs(SPARE_LIFE_SECS - MAX_TIMEOUT_SECS - 60);
const MAX_RUNNING: usize = 2;
const NAME_PREFIX: &str = "tylluan-sbx-";
const MAX_PENDING_PER_OWNER: usize = 8;
const MAX_PENDING: usize = 32;

/// A private directory on the host, removed when dropped.
struct Staging(PathBuf);

impl Staging {
    fn new(base: &Path) -> Result<Self, SandboxError> {
        let dir = super::private_dir::create(base, &uuid::Uuid::new_v4().simple().to_string())
            .map_err(|e| SandboxError::Failed(format!("staging directory: {e}")))?;
        Ok(Self(dir))
    }

    fn work(&self) -> PathBuf {
        self.0.join("work")
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Machine {
    name: String,
    staging: Staging,
    born: Instant,
}

/// Changes waiting for the caller to apply or discard them.
struct Pending {
    id: String,
    owner: String,
    source: PathBuf,
    staging: Staging,
    manifest: Manifest,
    changes: Vec<Change>,
}

pub struct Request {
    pub command: String,
    /// Already authorised and resolved by `workspace::resolve_source`.
    pub source: Option<PathBuf>,
    pub network: bool,
    pub image: Option<String>,
    pub timeout_secs: u64,
    /// Credential identity that may later apply the changes.
    pub owner: String,
}

#[derive(Debug, serde::Serialize)]
pub struct Report {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
    /// The command ran on a machine booted in advance.
    pub warm: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub changes: Vec<Change>,
    pub not_copied: Vec<String>,
}

pub struct SandboxService {
    runner: Arc<dyn MsbRunner>,
    base: PathBuf,
    data_dir: PathBuf,
    image: String,
    /// Keep a booted spare for the next command.
    prewarm: bool,
    spare: Mutex<Option<Machine>>,
    warming: tokio::sync::Mutex<()>,
    swept: tokio::sync::OnceCell<()>,
    running: tokio::sync::Semaphore,
    pending: Mutex<Vec<Pending>>,
}

impl SandboxService {
    pub fn new(
        runner: Arc<dyn MsbRunner>,
        base: PathBuf,
        data_dir: PathBuf,
        image: String,
        prewarm: bool,
    ) -> Self {
        Self {
            runner,
            base,
            data_dir,
            image,
            prewarm,
            spare: Mutex::new(None),
            warming: tokio::sync::Mutex::new(()),
            swept: tokio::sync::OnceCell::new(),
            running: tokio::sync::Semaphore::new(MAX_RUNNING),
            pending: Mutex::new(Vec::new()),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    async fn msb(&self, args: Vec<String>, limit: Duration) -> Result<Output, SandboxError> {
        self.runner
            .run(&args, limit, MAX_OUTPUT_BYTES)
            .await
            .map_err(|e| SandboxError::Unavailable(format!("cannot run msb ({e})")))
    }

    /// Fails unless `msb` is there and is the pinned release.
    pub async fn check(&self) -> Result<(), SandboxError> {
        let out = self.msb(vec!["--version".into()], CONTROL_LIMIT).await?;
        let pinned = out
            .stdout
            .split_whitespace()
            .any(|w| w.trim_start_matches('v') == PINNED_VERSION);
        if out.ok() && pinned {
            Ok(())
        } else {
            Err(SandboxError::Unavailable(format!(
                "msb {PINNED_VERSION} is required, found '{}'",
                out.stdout.trim()
            )))
        }
    }

    /// Removes the dead machines a killed kernel left behind. Running ones
    /// stay: they may belong to another instance and expire by themselves.
    async fn sweep(&self) {
        let Ok(out) = self.msb(vec!["list".into()], CONTROL_LIMIT).await else {
            return;
        };
        for line in out.stdout.lines() {
            let mut cols = line.split_whitespace();
            let (Some(name), Some(_image), Some(status)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            if name.starts_with(NAME_PREFIX) && matches!(status, "crashed" | "stopped") {
                self.destroy(name).await;
            }
        }
    }

    async fn boot(&self, image: &str, network: bool) -> Result<Machine, SandboxError> {
        self.swept.get_or_init(|| self.sweep()).await;
        let staging = Staging::new(&self.base)?;
        let name = format!(
            "{NAME_PREFIX}{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        );
        let mount = plain_path(&staging.work())?;
        let args = create_args(&name, image, &mount, network, SPARE_LIFE_SECS);
        let out = self.msb(args, BOOT_LIMIT).await?;
        if !out.ok() {
            self.destroy(&name).await;
            return Err(SandboxError::Unavailable(format!(
                "the machine did not boot: {}",
                out.stderr.trim()
            )));
        }
        Ok(Machine {
            name,
            staging,
            born: Instant::now(),
        })
    }

    async fn destroy(&self, name: &str) {
        match self.msb(remove_args(name), CONTROL_LIMIT).await {
            Ok(out) if out.ok() => {}
            _ => tracing::warn!("sandbox: machine '{name}' was not removed; it expires by itself"),
        }
    }

    fn take_spare(&self) -> Option<Machine> {
        self.spare.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Boots the spare if there is none.
    pub async fn refill(&self) -> Result<(), SandboxError> {
        let _one_at_a_time = self.warming.lock().await;
        if self
            .spare
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return Ok(());
        }
        let machine = self.boot(&self.image, false).await?;
        *self.spare.lock().unwrap_or_else(|e| e.into_inner()) = Some(machine);
        Ok(())
    }

    pub async fn execute(self: &Arc<Self>, req: Request) -> Result<Report, SandboxError> {
        let image = req.image.clone().unwrap_or_else(|| self.image.clone());
        validate_image(&image)?;
        self.check().await?;
        let _slot = self
            .running
            .acquire()
            .await
            .map_err(|e| SandboxError::Failed(e.to_string()))?;

        // The spare has the default image and no network.
        let mut machine = None;
        if !req.network && image == self.image {
            match self.take_spare() {
                Some(m) if m.born.elapsed() < SPARE_MAX_AGE => machine = Some(m),
                Some(old) => self.destroy(&old.name).await,
                None => {}
            }
        }
        let warm = machine.is_some();
        let machine = match machine {
            Some(m) => m,
            None => self.boot(&image, req.network).await?,
        };

        let ran = self.run_on(&machine, &req).await;
        // Destroyed before reading the result, so nothing writes to it later.
        self.destroy(&machine.name).await;
        if self.prewarm {
            let me = Arc::clone(self);
            tokio::spawn(async move {
                if let Err(e) = me.refill().await {
                    tracing::warn!("sandbox: no spare machine: {e}");
                }
            });
        }
        let (out, copied) = ran?;

        let mut report = Report {
            exit_code: out.code,
            stdout: out.stdout,
            stderr: out.stderr,
            truncated: out.truncated,
            timed_out: out.timed_out,
            warm,
            id: None,
            changes: Vec::new(),
            not_copied: Vec::new(),
        };
        if let (Some(source), Some((manifest, skipped))) = (req.source, copied) {
            let (changes, _) =
                workspace::changes(&source, &machine.staging.work(), &manifest, &self.data_dir)?;
            report.not_copied = skipped;
            report.changes = changes.clone();
            if !changes.is_empty() {
                let id = uuid::Uuid::new_v4().simple().to_string();
                report.id = Some(id.clone());
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                make_room(&mut pending, &req.owner);
                pending.push(Pending {
                    id,
                    owner: req.owner,
                    source,
                    staging: machine.staging,
                    manifest,
                    changes,
                });
            }
        }
        Ok(report)
    }

    async fn run_on(
        &self,
        machine: &Machine,
        req: &Request,
    ) -> Result<(Output, Option<(Manifest, Vec<String>)>), SandboxError> {
        let copied = match &req.source {
            Some(source) => Some(workspace::copy_into(
                source,
                &machine.staging.work(),
                &self.data_dir,
            )?),
            None => None,
        };
        // msb enforces the timeout in the guest; the host limit is the backstop.
        let limit = Duration::from_secs(req.timeout_secs + 15);
        let out = self
            .msb(
                exec_args(&machine.name, &req.command, req.timeout_secs),
                limit,
            )
            .await?;
        Ok((out, copied))
    }

    fn take_pending(&self, id: &str, owner: &str) -> Result<Pending, SandboxError> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let at = pending
            .iter()
            .position(|p| p.id == id && p.owner == owner)
            .ok_or_else(|| {
                SandboxError::Denied(format!("no pending changes '{id}' for this caller"))
            })?;
        Ok(pending.remove(at))
    }

    /// Writes reviewed changes to the original. On refusal they stay pending.
    pub fn apply(&self, id: &str, owner: &str) -> Result<usize, SandboxError> {
        let p = self.take_pending(id, owner)?;
        let result = workspace::apply(
            &p.source,
            &p.staging.work(),
            &p.manifest,
            &p.changes,
            &self.data_dir,
        );
        if result.is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(p);
        }
        result
    }

    pub fn discard(&self, id: &str, owner: &str) -> Result<(), SandboxError> {
        self.take_pending(id, owner).map(drop)
    }
}

/// Drops the oldest entry of this caller at its cap; at the global cap, the
/// oldest of whoever holds the most.
fn make_room(pending: &mut Vec<Pending>, owner: &str) {
    let held = |list: &[Pending], who: &str| list.iter().filter(|p| p.owner == who).count();
    let victim = if held(pending, owner) >= MAX_PENDING_PER_OWNER {
        pending.iter().position(|p| p.owner == owner)
    } else if pending.len() >= MAX_PENDING {
        let most = pending.iter().map(|p| held(pending, &p.owner)).max();
        pending
            .iter()
            .position(|p| Some(held(pending, &p.owner)) == most)
    } else {
        None
    };
    if let Some(at) = victim {
        pending.remove(at);
    }
}

/// The path as `msb` expects it: without the Windows verbatim prefix and with
/// no character its `SOURCE:DEST[:OPTIONS]` syntax would split on.
pub fn plain_path(path: &Path) -> Result<String, SandboxError> {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let after_drive = if cfg!(windows) {
        text.get(2..).unwrap_or_default()
    } else {
        text
    };
    if after_drive.contains([':', ',']) {
        return Err(SandboxError::Failed(
            "the temporary directory path contains ':' or ','".into(),
        ));
    }
    Ok(text.to_string())
}
