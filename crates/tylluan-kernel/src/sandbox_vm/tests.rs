//! Against a simulated `msb`: it records every command line and plays the
//! guest by writing into the mounted directory.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use super::runner::{MsbRunner, Output, run_program};
use super::service::SandboxService;
use super::tool::{Caller, dispatch};
use super::*;

type Guest = Box<dyn Fn(&Path, &str) -> Output + Send + Sync>;

struct FakeMsb {
    version: &'static str,
    missing: bool,
    listing: &'static str,
    calls: Mutex<Vec<Vec<String>>>,
    mounts: Mutex<std::collections::HashMap<String, PathBuf>>,
    guest: Guest,
}

fn ok(stdout: &str) -> Output {
    Output {
        code: Some(0),
        stdout: stdout.into(),
        ..Output::default()
    }
}

impl FakeMsb {
    fn new(guest: impl Fn(&Path, &str) -> Output + Send + Sync + 'static) -> Self {
        Self {
            version: "msb 0.8.7",
            missing: false,
            listing: "",
            calls: Mutex::new(Vec::new()),
            mounts: Mutex::default(),
            guest: Box::new(guest),
        }
    }

    fn verbs(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c[0].clone())
            .collect()
    }

    fn calls_of(&self, verb: &str) -> Vec<Vec<String>> {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|c| c[0] == verb).cloned().collect()
    }
}

fn value_of<'a>(args: &'a [String], flag: &str) -> &'a str {
    &args[args.iter().position(|a| a == flag).expect(flag) + 1]
}

#[async_trait::async_trait]
impl MsbRunner for FakeMsb {
    async fn run(&self, args: &[String], _: Duration, _: usize) -> std::io::Result<Output> {
        if self.missing {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        self.calls.lock().unwrap().push(args.to_vec());
        Ok(match args[0].as_str() {
            "--version" => ok(self.version),
            "list" => ok(self.listing),
            "create" => {
                let spec = value_of(args, "--mount-dir");
                let host = spec.strip_suffix(":/workspace").expect("guest dir");
                let name = value_of(args, "--name").to_string();
                self.mounts.lock().unwrap().insert(name, host.into());
                ok("")
            }
            "exec" => {
                let name = &args[args.iter().position(|a| a == "--").unwrap() - 1];
                let work = self.mounts.lock().unwrap()[name].clone();
                (self.guest)(&work, args.last().unwrap())
            }
            _ => ok(""),
        })
    }
}

struct Rig {
    _tmp: tempfile::TempDir,
    project: PathBuf,
    data: PathBuf,
    msb: Arc<FakeMsb>,
    service: Arc<SandboxService>,
}

fn rig_with(msb: FakeMsb, prewarm: bool) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    let data = project.join("data");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(project.join("src/a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(project.join("keep.txt"), "keep\n").unwrap();
    let msb = Arc::new(msb);
    let service = Arc::new(SandboxService::new(
        msb.clone(),
        tmp.path().join("staging"),
        data.clone(),
        "python".into(),
        prewarm,
    ));
    Rig {
        _tmp: tmp,
        project,
        data,
        msb,
        service,
    }
}

fn rig(guest: impl Fn(&Path, &str) -> Output + Send + Sync + 'static) -> Rig {
    rig_with(FakeMsb::new(guest), false)
}

/// Deletes everything it sees, edits nothing else.
fn destructive(work: &Path, _: &str) -> Output {
    for entry in std::fs::read_dir(work).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            std::fs::remove_dir_all(path).unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }
    ok("")
}

fn editor(work: &Path, _: &str) -> Output {
    std::fs::write(work.join("src/a.txt"), "one\nTWO\n").unwrap();
    std::fs::write(work.join("new.txt"), "new\n").unwrap();
    ok("done")
}

fn own() -> Caller {
    Caller {
        owner: "agent-a".into(),
        restricted: false,
        root: None,
    }
}

async fn call(
    r: &Rig,
    caller: Caller,
    args: serde_json::Value,
) -> Result<serde_json::Value, SandboxError> {
    dispatch(&r.service, caller, args.as_object().unwrap()).await
}

async fn run_in_project(r: &Rig) -> serde_json::Value {
    call(r, own(), json!({"command": "x", "folder": r.project}))
        .await
        .unwrap()
}

fn read(p: PathBuf) -> String {
    std::fs::read_to_string(p).unwrap()
}

#[tokio::test]
async fn without_msb_nothing_is_executed() {
    let mut msb = FakeMsb::new(|_, _| panic!("guest reached"));
    msb.missing = true;
    let r = rig_with(msb, false);
    for restricted in [false, true] {
        let caller = Caller {
            restricted,
            ..own()
        };
        let e = call(&r, caller, json!({"command": "echo hi"}))
            .await
            .unwrap_err();
        assert!(matches!(e, SandboxError::Unavailable(_)), "{e}");
    }
}

#[tokio::test]
async fn another_msb_release_is_refused() {
    let mut msb = FakeMsb::new(|_, _| ok(""));
    msb.version = "msb 0.9.0";
    let r = rig_with(msb, false);
    let e = call(&r, own(), json!({"command": "x"})).await.unwrap_err();
    assert!(matches!(e, SandboxError::Unavailable(_)), "{e}");
    assert_eq!(r.msb.verbs(), ["--version"]);
}

#[tokio::test]
async fn defaults_are_no_network_two_cores_4g_and_a_time_limit() {
    let r = rig(|_, _| ok("hi"));
    let out = call(&r, own(), json!({"command": "echo hi"}))
        .await
        .unwrap();
    assert_eq!(out["stdout"], "hi");
    let create = &r.msb.calls_of("create")[0];
    assert!(create.contains(&"--no-net".to_string()), "{create:?}");
    assert_eq!(value_of(create, "--cpus"), "2");
    assert_eq!(value_of(create, "--memory"), "4096M");
    assert_eq!(value_of(create, "--max-duration"), "1800s");
    assert_eq!(create.last().unwrap(), "python");
    assert!(!create.iter().any(|a| a == "--env" || a == "-e"));
    let exec = &r.msb.calls_of("exec")[0];
    assert_eq!(value_of(exec, "--timeout"), "60s");
    assert_eq!(&exec[exec.len() - 4..], ["--", "sh", "-c", "echo hi"]);
    assert_eq!(r.msb.verbs(), ["--version", "list", "create", "exec", "rm"]);
}

#[tokio::test]
async fn timeout_is_capped() {
    let r = rig(|_, _| ok(""));
    call(&r, own(), json!({"command": "x", "timeout_secs": 999_999}))
        .await
        .unwrap();
    assert_eq!(value_of(&r.msb.calls_of("exec")[0], "--timeout"), "600s");
}

#[tokio::test]
async fn network_only_when_asked_and_never_for_restricted() {
    let r = rig(|_, _| ok(""));
    let restricted = Caller {
        restricted: true,
        ..own()
    };
    for args in [
        json!({"command": "x", "network": true}),
        json!({"command": "x", "image": "alpine"}),
    ] {
        let e = call(&r, restricted.clone(), args).await.unwrap_err();
        assert!(matches!(e, SandboxError::Denied(_)), "{e}");
    }
    assert!(r.msb.verbs().is_empty());
    call(&r, own(), json!({"command": "x", "network": true}))
        .await
        .unwrap();
    assert!(!r.msb.calls_of("create")[0].contains(&"--no-net".to_string()));
}

#[tokio::test]
async fn a_host_path_is_not_an_image() {
    let r = rig(|_, _| ok(""));
    let here = r.project.to_string_lossy().into_owned();
    for image in [
        "/",
        "./rootfs",
        "../x",
        "C:/Windows",
        "c:\\x",
        "-v",
        "a/../../b",
        here.as_str(),
    ] {
        let e = call(&r, own(), json!({"command": "x", "image": image}))
            .await
            .unwrap_err();
        assert!(matches!(e, SandboxError::Denied(_)), "{image}: {e}");
    }
    assert!(r.msb.calls_of("create").is_empty());
    validate_image("ghcr.io/org/img:1.2").unwrap();
}

#[tokio::test]
async fn a_destructive_command_leaves_the_original_intact() {
    let r = rig(destructive);
    let out = run_in_project(&r).await;
    assert_eq!(read(r.project.join("src/a.txt")), "one\ntwo\n");
    assert_eq!(read(r.project.join("keep.txt")), "keep\n");
    let kinds: Vec<_> = out["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].clone())
        .collect();
    assert_eq!(kinds, ["deleted", "deleted"]);
    // Only the kernel's staging directory is ever mounted.
    let create = &r.msb.calls_of("create")[0];
    let mounted = value_of(create, "--mount-dir");
    assert!(mounted.contains("staging"), "{mounted}");
    assert!(!mounted.contains("project"), "{mounted}");
}

#[tokio::test]
async fn changes_reach_the_original_only_on_apply() {
    let r = rig(editor);
    let out = run_in_project(&r).await;
    assert_eq!(read(r.project.join("src/a.txt")), "one\ntwo\n");
    assert!(!r.project.join("new.txt").exists());
    let diff = out["changes"].to_string();
    assert!(diff.contains("-two") && diff.contains("+TWO"), "{diff}");
    let id = out["id"].as_str().unwrap().to_string();

    // Somebody else's credential cannot apply them, nor a restricted one.
    let other = Caller {
        owner: "agent-b".into(),
        ..own()
    };
    call(&r, other, json!({"action": "apply", "id": id}))
        .await
        .unwrap_err();
    let restricted = Caller {
        restricted: true,
        ..own()
    };
    call(&r, restricted, json!({"action": "apply", "id": id}))
        .await
        .unwrap_err();
    assert!(!r.project.join("new.txt").exists());

    let done = call(&r, own(), json!({"action": "apply", "id": id}))
        .await
        .unwrap();
    assert_eq!(done["applied"], 2);
    assert_eq!(read(r.project.join("src/a.txt")), "one\nTWO\n");
    assert_eq!(read(r.project.join("new.txt")), "new\n");
}

#[tokio::test]
async fn apply_refuses_to_overwrite_newer_work() {
    let r = rig(editor);
    let id = run_in_project(&r).await["id"].clone();
    std::fs::write(r.project.join("src/a.txt"), "edited meanwhile\n").unwrap();
    let e = call(&r, own(), json!({"action": "apply", "id": id}))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("nothing was applied"), "{e}");
    assert_eq!(read(r.project.join("src/a.txt")), "edited meanwhile\n");
    assert!(!r.project.join("new.txt").exists());
}

#[tokio::test]
async fn discard_drops_the_working_copy() {
    let r = rig(editor);
    let id = run_in_project(&r).await["id"].clone();
    let work = r
        .msb
        .mounts
        .lock()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    assert!(work.exists());
    call(&r, own(), json!({"action": "discard", "id": id}))
        .await
        .unwrap();
    assert!(!work.exists());
    call(&r, own(), json!({"action": "apply", "id": id}))
        .await
        .unwrap_err();
}

#[tokio::test]
async fn secrets_and_tylluan_data_never_enter_the_machine() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let r = rig(move |work, _| {
        let scan = workspace::scan(work, Path::new("nowhere")).unwrap();
        let mut all: Vec<String> = scan.files.into_iter().map(|f| f.0).collect();
        all.extend(scan.skipped);
        *log.lock().unwrap() = all;
        ok("")
    });
    for f in [
        ".env",
        "server.PEM",
        "id_ed25519",
        "tylluan.toml",
        ".tylluan-token",
        "x.db",
    ] {
        std::fs::write(r.project.join(f), "secret").unwrap();
    }
    std::fs::create_dir_all(r.project.join(".ssh")).unwrap();
    std::fs::write(r.project.join(".ssh/config"), "secret").unwrap();
    std::fs::write(r.data.join("memory.json"), "secret").unwrap();
    run_in_project(&r).await;
    assert_eq!(*seen.lock().unwrap(), ["keep.txt", "src/a.txt"]);

    for folder in [r.data.clone(), r.project.join(".ssh")] {
        let e = call(&r, own(), json!({"command": "x", "folder": folder}))
            .await
            .unwrap_err();
        assert!(matches!(e, SandboxError::Denied(_)), "{e}");
    }
}

#[tokio::test]
async fn the_guest_cannot_plant_protected_files_on_apply() {
    let r = rig(|work, _| {
        std::fs::create_dir_all(work.join(".git/hooks")).unwrap();
        std::fs::write(work.join(".git/hooks/pre-commit"), "evil").unwrap();
        std::fs::write(work.join(".env"), "evil").unwrap();
        ok("")
    });
    let out = run_in_project(&r).await;
    assert_eq!(out["changes"], json!([]));

    // Even a forged change list cannot write there, nor outside the folder.
    for path in [
        ".git/hooks/pre-commit",
        ".env",
        "../escape",
        "a\\..\\b",
        "x:stream",
    ] {
        let change = workspace::Change {
            path: path.into(),
            kind: workspace::Kind::Added,
            diff: None,
            new_hash: None,
        };
        let e = workspace::apply(
            &r.project,
            &r.project,
            &Default::default(),
            &[change],
            &r.data,
        );
        assert!(matches!(e, Err(SandboxError::Denied(_))), "{path}: {e:?}");
    }
}

#[tokio::test]
async fn links_made_by_the_guest_are_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("host-secret.txt"), "host secret").unwrap();
    let target = outside.clone();
    let r = rig(move |work, _| {
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, work.join("link")).unwrap();
        // A junction needs no privilege on Windows.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(work.join("link"))
                .arg(&target)
                .output()
                .unwrap()
                .status
                .success()
        );
        ok("")
    });
    let out = run_in_project(&r).await;
    assert_eq!(out["changes"], json!([]), "{out}");
    assert!(outside.join("host-secret.txt").exists());
}

#[tokio::test]
async fn a_restricted_caller_stays_inside_its_root() {
    let r = rig(|_, _| ok(""));
    let outside = tempfile::tempdir().unwrap();
    let args = json!({"command": "x", "folder": outside.path()});
    for root in [None, Some(r.project.clone())] {
        let caller = Caller {
            restricted: true,
            root,
            ..own()
        };
        let e = call(&r, caller, args.clone()).await.unwrap_err();
        assert!(matches!(e, SandboxError::Denied(_)), "{e}");
    }
    let inside = Caller {
        restricted: true,
        root: Some(r.project.clone()),
        ..own()
    };
    call(
        &r,
        inside,
        json!({"command": "x", "folder": r.project.join("src")}),
    )
    .await
    .unwrap();
    call(&r, own(), args).await.unwrap();
}

#[tokio::test]
async fn dead_machines_of_an_earlier_kernel_are_removed_once() {
    let mut msb = FakeMsb::new(|_, _| ok(""));
    msb.listing = "NAME IMAGE STATUS CREATED\n\
        tylluan-sbx-aaa python crashed 2027-01-01 05:35:42\n\
        tylluan-sbx-bbb python stopped 2027-01-01 05:35:42\n\
        tylluan-sbx-ccc python running 2027-01-01 05:35:42\n\
        somebody-else python crashed 2027-01-01 05:35:42\n";
    let r = rig_with(msb, false);
    call(&r, own(), json!({"command": "x"})).await.unwrap();
    call(&r, own(), json!({"command": "x"})).await.unwrap();
    let removed: Vec<String> = r
        .msb
        .calls_of("rm")
        .iter()
        .map(|c| c.last().unwrap().clone())
        .collect();
    assert_eq!(r.msb.calls_of("list").len(), 1);
    assert_eq!(removed.iter().filter(|n| *n == "tylluan-sbx-aaa").count(), 1);
    assert_eq!(removed.iter().filter(|n| *n == "tylluan-sbx-bbb").count(), 1);
    assert!(!removed.iter().any(|n| n == "tylluan-sbx-ccc"), "in use");
    assert!(!removed.iter().any(|n| n == "somebody-else"), "not ours");
}

#[tokio::test]
async fn the_spare_is_used_once_and_replaced() {
    let r = rig_with(FakeMsb::new(|_, _| ok("")), true);
    r.service.refill().await.unwrap();
    let spare = value_of(&r.msb.calls_of("create")[0], "--name").to_string();
    let out = call(&r, own(), json!({"command": "x"})).await.unwrap();
    assert_eq!(out["warm"], true);
    assert_eq!(r.msb.calls_of("rm")[0].last().unwrap(), &spare);
    for _ in 0..200 {
        if r.msb.calls_of("create").len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(r.msb.calls_of("create").len(), 2, "a new spare is booted");
    // Network needs its own machine: the spare has none.
    let out = call(&r, own(), json!({"command": "x", "network": true}))
        .await
        .unwrap();
    assert_eq!(out["warm"], false);
}

#[tokio::test]
async fn a_machine_that_does_not_boot_runs_nothing_and_is_removed() {
    struct NoBoot(FakeMsb);
    #[async_trait::async_trait]
    impl MsbRunner for NoBoot {
        async fn run(&self, a: &[String], l: Duration, c: usize) -> std::io::Result<Output> {
            let out = self.0.run(a, l, c).await?;
            Ok(if a[0] == "create" {
                Output {
                    code: Some(1),
                    stderr: "no hypervisor".into(),
                    ..Output::default()
                }
            } else {
                out
            })
        }
    }
    let msb = Arc::new(NoBoot(FakeMsb::new(|_, _| panic!("guest reached"))));
    let tmp = tempfile::tempdir().unwrap();
    let service = Arc::new(SandboxService::new(
        msb.clone(),
        tmp.path().into(),
        tmp.path().join("data"),
        "python".into(),
        false,
    ));
    let args = json!({"command": "x"});
    let e = dispatch(&service, own(), args.as_object().unwrap())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("no hypervisor"), "{e}");
    assert_eq!(msb.0.verbs(), ["--version", "list", "create", "rm"]);
}

fn shell(script: &str) -> (PathBuf, Vec<String>) {
    if cfg!(windows) {
        ("cmd".into(), vec!["/C".into(), script.into()])
    } else {
        ("sh".into(), vec!["-c".into(), script.into()])
    }
}

#[tokio::test]
async fn the_host_process_is_bounded_in_time_output_and_environment() {
    let (program, args) = shell("echo 0123456789abcdef");
    let out = run_program(&program, &args, Duration::from_secs(20), 4)
        .await
        .unwrap();
    assert_eq!(out.stdout, "0123");
    assert!(out.truncated && out.ok());

    // Cargo sets this for the test process; the child must not inherit it.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let script = if cfg!(windows) {
        "set CARGO_MANIFEST_DIR"
    } else {
        "printenv CARGO_MANIFEST_DIR"
    };
    let (program, args) = shell(script);
    let out = run_program(&program, &args, Duration::from_secs(20), 4096)
        .await
        .unwrap();
    assert!(!out.ok(), "{}", out.stdout);

    let (program, args) = shell(if cfg!(windows) {
        "ping -n 30 127.0.0.1"
    } else {
        "sleep 30"
    });
    let started = std::time::Instant::now();
    let out = run_program(&program, &args, Duration::from_millis(300), 64)
        .await
        .unwrap();
    assert!(out.timed_out && !out.ok());
    assert!(started.elapsed() < Duration::from_secs(15));
}

/// Review finding 1: on an NTFS volume with 8.3 names `GIT~1` is `.git`.
#[tokio::test]
async fn a_short_name_cannot_reach_a_protected_directory() {
    // 8.3 names only exist on Windows.
    if !cfg!(windows) {
        return;
    }
    let r = rig(|work, _| {
        std::fs::create_dir_all(work.join("GIT~1/hooks")).unwrap();
        std::fs::write(work.join("GIT~1/hooks/pre-commit"), "evil").unwrap();
        ok("")
    });
    let hooks = r.project.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    if !r.project.join("GIT~1").exists() {
        eprintln!("SKIPPED: this volume has no 8.3 names");
        return;
    }
    let id = run_in_project(&r).await["id"].clone();
    let applied = call(&r, own(), json!({"action": "apply", "id": id})).await;
    assert!(!hooks.join("pre-commit").exists(), "written into .git");
    assert!(
        matches!(applied, Err(SandboxError::Denied(_))),
        "{applied:?}"
    );
}

#[tokio::test]
async fn apply_never_writes_into_tylluans_data() {
    let r = rig(|work, _| {
        std::fs::create_dir_all(work.join("data")).unwrap();
        std::fs::write(work.join("data/planted.json"), "evil").unwrap();
        ok("")
    });
    let id = run_in_project(&r).await["id"].clone();
    let applied = call(&r, own(), json!({"action": "apply", "id": id})).await;
    assert!(!r.data.join("planted.json").exists());
    assert!(
        matches!(applied, Err(SandboxError::Denied(_))),
        "{applied:?}"
    );
}

/// Review finding 2.
#[test]
fn key_files_and_config_backups_are_not_copied() {
    let tmp = tempfile::tempdir().unwrap();
    let secrets = [
        "tylluan.toml.bak-1767000000000",
        "agents.toml.bak-1",
        "forja.toml",
        ".tylluan-db-key",
        ".tylluan-defense-key",
        ".cargo/credentials.toml",
        "secrets.toml",
        "secrets.json",
        "secrets.yaml",
        ".pgpass",
        ".config/gh/hosts.yml",
    ];
    let plain = ["Cargo.toml", "credentials.rs", "hosts.yml", "secrets.rs"];
    for f in secrets.iter().chain(&plain) {
        let path = tmp.path().join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }
    let scan = workspace::scan(tmp.path(), Path::new("nowhere")).unwrap();
    let mut copied: Vec<&str> = scan.files.iter().map(|f| f.0.as_str()).collect();
    copied.sort_unstable();
    assert_eq!(copied, plain);
}

#[tokio::test]
async fn a_file_turned_into_a_directory_applies_whole() {
    let r = rig(|work, _| {
        std::fs::remove_file(work.join("keep.txt")).unwrap();
        std::fs::create_dir(work.join("keep.txt")).unwrap();
        std::fs::write(work.join("keep.txt/inner"), "in").unwrap();
        ok("")
    });
    let id = run_in_project(&r).await["id"].clone();
    call(&r, own(), json!({"action": "apply", "id": id}))
        .await
        .unwrap();
    assert_eq!(read(r.project.join("keep.txt/inner")), "in");
}

#[tokio::test]
async fn one_caller_cannot_evict_anothers_pending_changes() {
    let r = rig(editor);
    let first = run_in_project(&r).await["id"].clone();
    let other = Caller {
        owner: "agent-b".into(),
        ..own()
    };
    for _ in 0..12 {
        call(
            &r,
            other.clone(),
            json!({"command": "x", "folder": r.project}),
        )
        .await
        .unwrap();
    }
    call(&r, own(), json!({"action": "discard", "id": first}))
        .await
        .unwrap();
}
