//! What each start checks and updates (CAMINO 6.4 and 6.5).
//!
//! 6.4: say what is missing (Python, its venv, git) and the command or link
//! that fixes it.
//!
//! 6.5: bring the guild venv up to the versions pinned by the installed
//! release. Only `<exe dir>/guilds/requirements-hashes.txt` is ever installed,
//! only with `--require-hashes`, and only into `<install>/.venv` next to the
//! binaries. The current directory is never consulted: a downloaded repository
//! must not be able to choose what gets installed. If it fails (no network,
//! locked files) the kernel starts with what is there and the reason is printed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// Supported Python range, same as the installers (3.11 to 3.14).
const PYTHON_MIN: (u32, u32) = (3, 11);
const PYTHON_MAX_TESTED: (u32, u32) = (3, 14);
const GUILD_IMPORTS: &str = "from mcp.server.fastmcp import FastMCP; import psutil";
const STAMP_FILE: &str = ".tylluan-requirements.sha256";
const OPT_OUT_ENV: &str = "TYLLUAN_NO_AUTO_DEPS";
/// On the supported platforms every pinned package has a wheel, so no source
/// distribution (which runs code while building) is ever accepted there.
const WHEELS_ONLY: bool = cfg!(all(target_arch = "x86_64", any(target_os = "windows", target_os = "linux")));
const PIP_DEADLINE: Duration = Duration::from_secs(600);

/// The pieces of an installation that the update is allowed to touch.
#[derive(Debug, PartialEq, Eq)]
pub struct Install {
    pub requirements: PathBuf,
    pub venv: PathBuf,
}

impl Install {
    /// `None` when `exe_dir` is not an installation (source checkout, bare
    /// name found on PATH): there is nothing pinned to apply there.
    pub fn from_exe_dir(exe_dir: &Path) -> Option<Self> {
        if !exe_dir.is_absolute() {
            return None;
        }
        let requirements = exe_dir.join("guilds").join("requirements-hashes.txt");
        let venv = exe_dir.parent()?.join(".venv");
        (requirements.is_file() && venv_python(&venv).is_file())
            .then_some(Self { requirements, venv })
    }
}

fn venv_python(venv: &Path) -> PathBuf {
    if cfg!(windows) {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    UpToDate,
    Updated,
    Failed(String),
}

/// Executes an interpreter with arguments; `Err` carries why it did not finish well.
type Runner<'a> = dyn FnMut(&Path, &[OsString]) -> Result<(), String> + 'a;

/// Install the pinned requirements when they differ from what was last applied.
/// `run` executes the interpreter; the stamp is written only after success, so
/// a failed attempt is retried on the next start.
pub fn sync(install: &Install, run: &mut Runner) -> SyncOutcome {
    let bytes = match std::fs::read(&install.requirements) {
        Ok(bytes) => bytes,
        Err(e) => return SyncOutcome::Failed(format!("no puedo leer las versiones fijadas: {e}")),
    };
    let wanted = hex::encode(Sha256::digest(&bytes));
    let stamp = install.venv.join(STAMP_FILE);
    if std::fs::read_to_string(&stamp).is_ok_and(|have| have.trim() == wanted) {
        return SyncOutcome::UpToDate;
    }
    let python = venv_python(&install.venv);
    // `-I`: a `pip/` directory in the cwd must not shadow the real pip.
    let mut args: Vec<OsString> = [
        "-I", "-m", "pip", "install", "--require-hashes", "--disable-pip-version-check",
        "--no-input", "--quiet", "--timeout", "10", "--retries", "1", "-r",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(install.requirements.clone().into_os_string());
    if WHEELS_ONLY {
        args.push("--only-binary=:all:".into());
    }
    if let Err(e) = run(&python, &args) {
        return SyncOutcome::Failed(format!("pip no terminó ({e})"));
    }
    if let Err(e) = run(&python, &["-I", "-c", GUILD_IMPORTS].map(OsString::from)) {
        return SyncOutcome::Failed(format!("las dependencias siguen sin importar ({e})"));
    }
    match std::fs::write(&stamp, &wanted) {
        Ok(()) => SyncOutcome::Updated,
        Err(e) => SyncOutcome::Failed(format!("actualizado, pero no puedo anotarlo: {e}")),
    }
}

/// Children run from their own directory, never from the operator's: before
/// Python 3.11 `-I -m` still puts the current directory on `sys.path`.
fn command_from_own_dir(program: &Path) -> Command {
    let mut command = Command::new(program);
    if let Some(dir) = program.parent().filter(|_| program.is_absolute()) {
        command.current_dir(dir);
    }
    command
}

/// Run a program and give up (killing only our own child) after `deadline`.
fn run_with_deadline(program: &Path, args: &[OsString], deadline: Duration) -> Result<(), String> {
    let mut child = command_from_own_dir(program)
        .args(args)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("código de salida {:?}", status.code())),
            Ok(None) if start.elapsed() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("más de {} s", deadline.as_secs()));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// What the machine has, as far as the check cares.
#[derive(Debug, Default)]
pub struct Probe {
    /// The guild venv exists and imports what the guilds need.
    pub venv_ok: bool,
    /// Where the venv is (or should be created).
    pub venv: PathBuf,
    /// Newest usable system Python, as `(command, version)`.
    pub python: Option<(String, (u32, u32))>,
    pub git: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Missing {
    pub what: String,
    pub how: String,
    /// Without it some tools will not work; optional pieces do not count.
    pub required: bool,
}

/// Parse `Python 3.12.4` into `(3, 12)`.
pub fn parse_python_version(output: &str) -> Option<(u32, u32)> {
    let mut parts = output.trim().strip_prefix("Python ")?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Pure: turn what was probed into what the operator has to do.
pub fn missing(probe: &Probe) -> Vec<Missing> {
    let mut out = Vec::new();
    if !probe.venv_ok {
        let install_python = if cfg!(windows) {
            "winget install --id Python.Python.3.12 --exact --scope user  (o https://www.python.org/downloads/)"
        } else {
            "instala Python 3.11 o posterior y su módulo venv (Debian/Ubuntu: sudo apt install python3-venv) o https://www.python.org/downloads/"
        };
        match &probe.python {
            None => out.push(Missing {
                what: "Python 3.11-3.14: no lo encuentro. Las herramientas en Python no funcionarán".into(),
                how: install_python.into(),
                required: true,
            }),
            Some((command, (major, minor))) if (*major, *minor) < PYTHON_MIN => out.push(Missing {
                what: format!("Python {major}.{minor} (`{command}`) es demasiado viejo: hace falta 3.11-3.14"),
                how: install_python.into(),
                required: true,
            }),
            Some((command, version)) => {
                let untested = if *version > PYTHON_MAX_TESTED { " (versión sin probar)" } else { "" };
                let python = venv_python(&probe.venv);
                out.push(Missing {
                    what: format!("las dependencias de las herramientas en Python{untested}"),
                    how: format!(
                        "{command} -m venv \"{}\"  y después  \"{}\" -m pip install --require-hashes -r <carpeta de Tylluan>/bin/guilds/requirements-hashes.txt",
                        probe.venv.display(),
                        python.display()
                    ),
                    required: true,
                });
            }
        }
    }
    if !probe.git {
        out.push(Missing {
            what: "git (opcional: lo usan las herramientas de repositorios)".into(),
            how: if cfg!(windows) {
                "winget install --id Git.Git --exact  (o https://git-scm.com/downloads)".into()
            } else {
                "instálalo con tu gestor de paquetes (https://git-scm.com/downloads)".into()
            },
            required: false,
        });
    }
    out
}

fn version_of(command: &str) -> Option<(u32, u32)> {
    let out = Command::new(command).arg("--version").stdin(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_python_version(&String::from_utf8_lossy(&out.stdout))
}

/// First supported Python among the usual names; otherwise the newest found.
fn system_python() -> Option<(String, (u32, u32))> {
    let mut found: Option<(String, (u32, u32))> = None;
    for command in ["python3.14", "python3.13", "python3.12", "python3.11", "python3", "python"] {
        let Some(version) = version_of(command) else { continue };
        if version >= PYTHON_MIN && version <= PYTHON_MAX_TESTED {
            return Some((command.to_string(), version));
        }
        if found.as_ref().is_none_or(|(_, best)| version > *best) {
            found = Some((command.to_string(), version));
        }
    }
    found
}

/// Same places the kernel looks, minus the current directory: the executable's
/// directory and two parents, then `~/.tylluan`. A relative directory (bare
/// name from PATH, `./`, `target/...`) is ignored: its ancestors are the
/// current directory, and the interpreter found there would be executed.
/// Returns the venv that exists and, always, where one should be created.
fn find_venv(exe_dir: &Path, home: Option<&Path>) -> (Option<PathBuf>, PathBuf) {
    let exe_dir = Some(exe_dir).filter(|dir| dir.is_absolute());
    let home_venv = home
        .filter(|h| h.is_absolute())
        .map(|h| h.join(".tylluan").join(".venv"));
    let found = exe_dir
        .into_iter()
        .flat_map(|dir| dir.ancestors().take(3))
        .map(|root| root.join(".venv"))
        .chain(home_venv.clone())
        .find(|venv| venv_python(venv).is_file());
    let wanted = found
        .clone()
        .or_else(|| exe_dir.and_then(Path::parent).map(|p| p.join(".venv")))
        .or(home_venv)
        .unwrap_or_else(|| PathBuf::from("<carpeta de Tylluan>").join(".venv"));
    (found, wanted)
}

pub fn probe(exe_dir: &Path, home: Option<&Path>) -> Probe {
    let (found, venv) = find_venv(exe_dir, home);
    let venv_ok = found.is_some_and(|venv| {
        command_from_own_dir(&venv_python(&venv))
            .args(["-I", "-c", GUILD_IMPORTS])
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|out| out.status.success())
    });
    Probe {
        venv_ok,
        venv,
        python: if venv_ok { None } else { system_python() },
        git: Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success()),
    }
}

/// Print what is missing. Returns `true` when nothing required is.
pub fn report(missing: &[Missing]) -> bool {
    for item in missing {
        let mark = if item.required { "⚠️  Falta" } else { "ℹ️  Falta" };
        println!("{mark} {}.\n     Arreglo: {}", item.what, item.how);
    }
    missing.iter().all(|item| !item.required)
}

/// Called before launching the kernel installed in `exe_dir`. Never fails.
pub fn on_start(exe_dir: &Path) {
    let opted_out = std::env::var_os(OPT_OUT_ENV).is_some_and(|v| v == "1");
    if let Some(install) = Install::from_exe_dir(exe_dir).filter(|_| !opted_out) {
        let mut run = |program: &Path, args: &[OsString]| run_with_deadline(program, args, PIP_DEADLINE);
        match sync(&install, &mut run) {
            SyncOutcome::UpToDate => {}
            SyncOutcome::Updated => println!("✅ Dependencias de las herramientas al día."),
            SyncOutcome::Failed(why) => println!(
                "⚠️  No se pudieron actualizar las dependencias: {why}. Arranco con las que hay; se reintenta en el próximo inicio."
            ),
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    report(&missing(&probe(exe_dir, home.as_deref())));
}

#[cfg(test)]
mod tests;
