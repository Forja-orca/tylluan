use super::*;

/// `<root>/bin/guilds/requirements-hashes.txt` plus a (fake) venv interpreter.
fn fake_install(root: &Path, requirements: &str) -> PathBuf {
    let bin = root.join("bin");
    std::fs::create_dir_all(bin.join("guilds")).unwrap();
    std::fs::write(bin.join("guilds").join("requirements-hashes.txt"), requirements).unwrap();
    let python = venv_python(&root.join(".venv"));
    std::fs::create_dir_all(python.parent().unwrap()).unwrap();
    std::fs::write(&python, "").unwrap();
    bin
}

type Calls = Vec<(PathBuf, Vec<String>)>;

/// With `fail`, pip fails but the old environment still imports (no network).
fn recorder(calls: &mut Calls, fail: bool) -> impl FnMut(&Path, &[OsString]) -> Result<(), String> {
    move |program, args| {
        let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        let is_pip = args.iter().any(|a| a == "pip");
        calls.push((program.to_path_buf(), args));
        if fail && is_pip { Err("sin red".to_string()) } else { Ok(()) }
    }
}

#[test]
fn old_install_is_updated_once_with_hashes_and_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_install(dir.path(), "a==1\n");
    let install = Install::from_exe_dir(&bin).expect("installation");
    let mut calls = Calls::new();
    assert_eq!(sync(&install, &mut recorder(&mut calls, false)), SyncOutcome::Updated);
    let (program, args) = &calls[0];
    assert_eq!(program, &venv_python(&dir.path().join(".venv")));
    assert_eq!(args[0], "-I");
    assert!(args.contains(&"--require-hashes".to_string()), "{args:?}");
    let list = args.iter().position(|a| a == "-r").map(|at| &args[at + 1]);
    assert_eq!(list.unwrap(), &install.requirements.to_string_lossy());
    assert_eq!(args.contains(&"--only-binary=:all:".to_string()), WHEELS_ONLY, "{args:?}");

    calls.clear();
    assert_eq!(sync(&install, &mut recorder(&mut calls, false)), SyncOutcome::UpToDate);
    assert!(calls.is_empty(), "no work, no network: {calls:?}");

    std::fs::write(&install.requirements, "a==2\n").unwrap();
    assert_eq!(sync(&install, &mut recorder(&mut calls, false)), SyncOutcome::Updated);
}

#[test]
fn a_failed_update_is_reported_and_retried() {
    let dir = tempfile::tempdir().unwrap();
    let install = Install::from_exe_dir(&fake_install(dir.path(), "a==1\n")).unwrap();
    let mut calls = Calls::new();
    let first = sync(&install, &mut recorder(&mut calls, true));
    assert!(matches!(&first, SyncOutcome::Failed(why) if why.contains("sin red")), "{first:?}");
    assert!(!install.venv.join(STAMP_FILE).exists());
    assert_eq!(sync(&install, &mut recorder(&mut calls, false)), SyncOutcome::Updated);
}

#[test]
fn only_a_real_installation_is_ever_updated() {
    // Relative executable directory (the `./target` fallbacks, a PATH name).
    assert_eq!(Install::from_exe_dir(Path::new("")), None);
    assert_eq!(Install::from_exe_dir(Path::new(".")), None);
    // No pinned file next to the binary: nothing to apply.
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(Install::from_exe_dir(&dir.path().join("bin")), None);
    // A complete installation reached by a relative path is still refused: it
    // would depend on the directory the command was typed in.
    let here = tempfile::tempdir_in(".").unwrap();
    fake_install(here.path(), "a==1\n");
    let relative = Path::new(here.path().file_name().unwrap()).join("bin");
    assert!(relative.join("guilds").is_dir(), "the relative path does resolve");
    assert_eq!(Install::from_exe_dir(&relative), None);
    // Pinned file but no venv: say it, do not create one behind the operator.
    let bin = fake_install(dir.path(), "a==1\n");
    std::fs::remove_dir_all(dir.path().join(".venv")).unwrap();
    assert_eq!(Install::from_exe_dir(&bin), None);
}

/// A downloaded repository with its own `.venv` must never be executed.
#[test]
fn a_venv_in_the_current_directory_is_never_chosen() {
    let here = tempfile::tempdir_in(".").unwrap();
    fake_install(here.path(), "a==1\n");
    let relative = Path::new(here.path().file_name().unwrap()).join("bin");
    assert!(venv_python(&relative.parent().unwrap().join(".venv")).is_file());
    let home = tempfile::tempdir().unwrap();
    for exe_dir in [relative.as_path(), Path::new(""), Path::new("."), Path::new("target/release")] {
        for home in [None, Some(home.path()), Some(Path::new("."))] {
            let (found, wanted) = find_venv(exe_dir, home);
            assert_eq!(found, None, "{exe_dir:?} {home:?}");
            assert!(wanted.is_absolute() || wanted.starts_with("<carpeta de Tylluan>"), "{wanted:?}");
        }
    }
}

#[test]
fn children_run_from_their_own_directory_not_the_operators() {
    let (program, args): (PathBuf, [&str; 2]) = if cfg!(windows) {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        (system.join("cmd.exe"), ["/c", "if exist cmd.exe (exit 0) else (exit 1)"])
    } else {
        (PathBuf::from("/bin/sh"), ["-c", "test -e sh"])
    };
    let args = args.map(OsString::from);
    assert_eq!(run_with_deadline(&program, &args, Duration::from_secs(20)), Ok(()));
}

#[test]
fn a_stuck_program_is_abandoned_at_the_deadline() {
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("ping", &["-n", "30", "127.0.0.1"])
    } else {
        ("sleep", &["30"])
    };
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let start = Instant::now();
    let out = run_with_deadline(Path::new(program), &args, Duration::from_secs(1));
    assert!(out.is_err());
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn versions_are_read_from_the_interpreter_output() {
    assert_eq!(parse_python_version("Python 3.14.3\r\n"), Some((3, 14)));
    assert_eq!(parse_python_version("Python was not found"), None);
}

#[test]
fn without_python_the_notice_says_how_to_get_it() {
    let out = missing(&Probe { git: true, ..Probe::default() });
    assert_eq!(out.len(), 1);
    assert!(out[0].required);
    assert!(out[0].how.contains("python.org/downloads"), "{}", out[0].how);
}

#[test]
fn an_old_python_is_named_with_the_range() {
    let probe = Probe { python: Some(("python3".into(), (3, 10))), git: true, ..Probe::default() };
    let out = missing(&probe);
    assert!(out[0].what.contains("3.10") && out[0].what.contains("3.11-3.14"), "{}", out[0].what);
}

#[test]
fn a_good_python_without_venv_gets_the_exact_command() {
    let probe = Probe {
        python: Some(("python3.11".into(), (3, 11))),
        venv: PathBuf::from("x").join(".venv"),
        git: true,
        ..Probe::default()
    };
    let out = missing(&probe);
    assert!(out[0].how.contains("python3.11 -m venv"), "{}", out[0].how);
    assert!(out[0].how.contains("--require-hashes"), "{}", out[0].how);
}

#[test]
fn nothing_to_say_when_everything_is_there_and_git_is_optional() {
    let mut probe = Probe { venv_ok: true, git: true, ..Probe::default() };
    assert!(missing(&probe).is_empty());
    probe.git = false;
    let out = missing(&probe);
    assert!(!out[0].required);
    assert!(report(&out), "an optional piece does not fail the check");
}

/// Real interpreter and real pip, no network: an old package is brought to the
/// pinned version from a local wheel, and without the wheel the failure is
/// reported and the old version stays.
///
/// `cargo test -p tylluan-cli requisitos -- --ignored` (needs Python on PATH).
#[test]
#[ignore = "needs a system Python"]
fn real_pip_updates_an_old_venv_and_survives_without_the_package() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (command, _) = system_python().expect("Python on PATH");
    let make_wheels = r#"
import hashlib, pathlib, sys, zipfile
root = pathlib.Path(sys.argv[1]); (root / "wheels").mkdir()
def wheel(name, version, files):
    path = root / "wheels" / f"{name}-{version}-py3-none-any.whl"
    info = f"{name}-{version}.dist-info"
    files = dict(files)
    files[f"{info}/METADATA"] = f"Metadata-Version: 2.1\nName: {name}\nVersion: {version}\n"
    files[f"{info}/WHEEL"] = "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n"
    files[f"{info}/RECORD"] = "".join(f"{n},,\n" for n in files) + f"{info}/RECORD,,\n"
    with zipfile.ZipFile(path, "w") as z:
        for n, body in files.items():
            z.writestr(n, body)
    return hashlib.sha256(path.read_bytes()).hexdigest()
for version in ("1.0", "2.0"):
    digest = wheel("mcp", version, {
        "mcp/__init__.py": f"VERSION = '{version}'\n", "mcp/server/__init__.py": "",
        "mcp/server/fastmcp.py": "class FastMCP: pass\n"})
    (root / f"req-{version}.txt").write_text(f"mcp=={version} --hash=sha256:{digest}\n")
ps = wheel("psutil", "1.0", {"psutil/__init__.py": ""})
for version in ("1.0", "2.0"):
    with open(root / f"req-{version}.txt", "a") as f:
        f.write(f"psutil==1.0 --hash=sha256:{ps}\n")
"#;
    let ok = |c: &mut Command| assert!(c.status().unwrap().success(), "{c:?}");
    ok(Command::new(&command).args(["-I", "-c", make_wheels]).arg(root));
    ok(Command::new(&command).args(["-I", "-m", "venv"]).arg(root.join(".venv")));
    let guilds = root.join("bin").join("guilds");
    std::fs::create_dir_all(&guilds).unwrap();
    let pin = guilds.join("requirements-hashes.txt");
    let python = venv_python(&root.join(".venv"));
    let installed = || {
        let out = Command::new(&python).args(["-I", "-c", "import mcp; print(mcp.VERSION)"]).output();
        String::from_utf8_lossy(&out.unwrap().stdout).trim().to_string()
    };
    // `-I` keeps pip's own PIP_* variables, so the test can forbid the network.
    let apply = |version: &str, wheels: &Path| {
        std::fs::copy(root.join(format!("req-{version}.txt")), &pin).unwrap();
        let install = Install::from_exe_dir(&root.join("bin")).unwrap();
        let mut run = |program: &Path, args: &[OsString]| {
            let status = Command::new(program)
                .args(args)
                .env("PIP_NO_INDEX", "1")
                .env("PIP_FIND_LINKS", wheels)
                .status()
                .map_err(|e| e.to_string())?;
            status.success().then_some(()).ok_or_else(|| format!("{status}"))
        };
        sync(&install, &mut run)
    };

    assert_eq!(apply("1.0", &root.join("wheels")), SyncOutcome::Updated);
    assert_eq!(installed(), "1.0");
    let offline = apply("2.0", &root.join("no-such-dir"));
    assert!(matches!(offline, SyncOutcome::Failed(_)), "{offline:?}");
    assert_eq!(installed(), "1.0", "the old environment stays usable");
    assert_eq!(apply("2.0", &root.join("wheels")), SyncOutcome::Updated);
    assert_eq!(installed(), "2.0");
}
