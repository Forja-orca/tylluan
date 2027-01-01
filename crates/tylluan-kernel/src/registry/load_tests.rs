//! Load control of the registry actor, driven against a fake HTTP MCP guild.

use super::actor::{RegistryActor, RegistryHandle};
use super::call_limits::CallLimits;
use super::guild_process::ensure_guild_running_shared;
use super::guild_process::{GuildLauncher, GuildProcess, GuildRegistry};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{watch, RwLock};

/// Fake guild: `initialize` can be delayed and `tools/call` is held until
/// `release()`.
struct Fake {
    url: String,
    inits: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    open: watch::Sender<bool>,
}

impl Fake {
    async fn start(init_delay: Duration) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let inits = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let (open, rx) = watch::channel(false);
        let (i2, c2) = (inits.clone(), calls.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let (inits, calls, mut rx) = (i2.clone(), c2.clone(), rx.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let body = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        let Some(end) = text.find("\r\n\r\n") else { continue };
                        let len: usize = text[..end]
                            .lines()
                            .filter_map(|l| l.split_once(':'))
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, v)| v.trim().parse().ok())
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break text[end + 4..].to_string();
                        }
                    };
                    let req: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                    let result = match req["method"].as_str().unwrap_or("") {
                        "initialize" => {
                            inits.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(init_delay).await;
                            serde_json::json!({})
                        }
                        "tools/list" => serde_json::json!({"tools": [
                            {"name": "t", "description": "t", "inputSchema": {"type": "object"}}
                        ]}),
                        "tools/call" => {
                            calls.fetch_add(1, Ordering::SeqCst);
                            let _ = rx.wait_for(|o| *o).await;
                            serde_json::json!({"content": [{"type": "text", "text": "ok"}]})
                        }
                        _ => serde_json::json!({}),
                    };
                    let out = serde_json::json!({"jsonrpc": "2.0", "id": req["id"], "result": result}).to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{out}",
                        out.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        Self { url, inits, calls, open }
    }

    fn release(&self) {
        let _ = self.open.send(true);
    }
}

fn registry_with(dir: &std::path::Path, url: &str, names: &[&str]) -> Arc<RwLock<GuildRegistry>> {
    let mut reg = GuildRegistry::new(dir.to_path_buf(), 300, Default::default(), 3)
        .with_state_dir(Some(dir.to_path_buf()));
    let limits = CallLimits::default();
    for name in names {
        let launcher = GuildLauncher::Http {
            url: url.to_string(),
            headers: HashMap::new(),
            timeout_ms: Some(30_000),
            allowed_hosts: Vec::new(),
        };
        let mut guild = GuildProcess::new(name, launcher, false, Some(3_600_000), 3);
        guild.call_limits = limits.clone();
        reg.guilds.insert(name.to_string(), guild);
    }
    Arc::new(RwLock::new(reg))
}

/// Actor sharing the test registry's own call budget, not the process one.
fn actor_for(registry: &Arc<RwLock<GuildRegistry>>) -> (RegistryActor, RegistryHandle) {
    let limits = registry.try_read().unwrap().guilds.values().next().unwrap().call_limits.clone();
    let (actor, handle) = RegistryActor::new(registry.clone());
    (actor.with_call_limits(limits), handle)
}

fn run_actor(registry: Arc<RwLock<GuildRegistry>>) -> RegistryHandle {
    let (actor, handle) = actor_for(&registry);
    tokio::spawn(actor.run());
    handle
}

fn params() -> rmcp::model::CallToolRequestParams {
    rmcp::model::CallToolRequestParams::new("t")
}

async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Sends `per_guild` calls to each guild and returns how many were turned away
/// while the guild was still holding every accepted call.
async fn flood(handle: &RegistryHandle, names: &[&str], per_guild: usize, fake: &Fake) -> (usize, usize) {
    let mut tasks = Vec::new();
    for name in names {
        for _ in 0..per_guild {
            let (h, n) = (handle.clone(), name.to_string());
            tasks.push(tokio::spawn(async move { h.call_tool(&n, params()).await }));
        }
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let early = tasks.iter().filter(|t| t.is_finished()).count();
    fake.release();
    let mut ok = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(r) if !r.is_error.unwrap_or(false) => ok += 1,
            Ok(r) => panic!("unexpected tool error: {r:?}"),
            Err(e) => assert!(e.to_string().contains("GUILD_BUSY"), "{e}"),
        }
    }
    (early, ok)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_guild_start_does_not_block_the_registry() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::from_secs(3)).await;
    let registry = registry_with(dir.path(), &fake.url, &["slow"]);
    let handle = run_actor(registry.clone());

    let h = handle.clone();
    let starting = tokio::spawn(async move { h.ensure_running("slow").await });
    let inits = fake.inits.clone();
    until("the start to begin", move || inits.load(Ordering::SeqCst) == 1).await;

    let t0 = Instant::now();
    drop(registry.write().await);
    handle.status_all().await.unwrap();
    assert!(t0.elapsed() < Duration::from_secs(1), "registry blocked for {:?}", t0.elapsed());

    starting.await.unwrap().unwrap();
    assert!(registry.read().await.guilds["slow"].is_running());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_starts_launch_the_guild_once() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::from_secs(1)).await;
    fake.release();
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    let handle = run_actor(registry.clone());

    let (h1, h2) = (handle.clone(), handle.clone());
    let a = tokio::spawn(async move { h1.ensure_running("g").await });
    let b = tokio::spawn(async move { h2.call_tool("g", params()).await });
    // Legacy callers hold the write lock across the whole start.
    let legacy_reg = registry.clone();
    let inits = fake.inits.clone();
    until("the start to begin", move || inits.load(Ordering::SeqCst) >= 1).await;
    let c = tokio::spawn(async move { legacy_reg.write().await.ensure_guild_running("g").await });

    a.await.unwrap().unwrap();
    assert!(!b.await.unwrap().unwrap().is_error.unwrap_or(false));
    c.await.unwrap().unwrap();
    assert_eq!(fake.inits.load(Ordering::SeqCst), 1, "the guild was started more than once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abandoned_start_is_still_published() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::from_secs(1)).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    let handle = run_actor(registry.clone());

    let gave_up = tokio::time::timeout(Duration::from_millis(200), handle.ensure_running("g")).await;
    assert!(gave_up.is_err());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(registry.read().await.guilds["g"].is_running());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn guild_stopped_while_starting_stays_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::from_secs(1)).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    let handle = run_actor(registry.clone());

    let h = handle.clone();
    let starting = tokio::spawn(async move { h.ensure_running("g").await });
    let inits = fake.inits.clone();
    until("the start to begin", move || inits.load(Ordering::SeqCst) == 1).await;
    handle.kill_guild("g").await.unwrap();

    let err = starting.await.unwrap().unwrap_err().to_string();
    assert!(err.contains("stopped while it was starting"), "{err}");
    assert!(!registry.read().await.guilds["g"].is_running());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_in_flight_are_capped_per_guild() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::ZERO).await;
    let handle = run_actor(registry_with(dir.path(), &fake.url, &["g"]));
    handle.ensure_running("g").await.unwrap();

    let (early, ok) = flood(&handle, &["g"], 70, &fake).await;
    assert_eq!((early, ok), (6, 64));
    // The slots come back once the calls finish.
    assert!(handle.call_tool("g", params()).await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_in_flight_are_capped_globally() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::ZERO).await;
    let names = ["g1", "g2", "g3", "g4", "g5"];
    let handle = run_actor(registry_with(dir.path(), &fake.url, &names));
    for n in names {
        handle.ensure_running(n).await.unwrap();
    }

    let (early, ok) = flood(&handle, &names, 60, &fake).await;
    assert_eq!((early, ok), (44, 256));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_deadline_covers_queue_and_execution() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::ZERO).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    let set_ceiling = |secs: u64| {
        let registry = registry.clone();
        async move {
            let mut reg = registry.write().await;
            reg.timeouts.tool_call_secs = secs;
            reg.timeouts.handshake_secs = 1;
        }
    };
    // The three slot holders get a longer budget (5 s) than the two queued
    // calls (3 s), so a queued call always expires before a slot frees up.
    set_ceiling(2).await;
    let (actor, handle) = actor_for(&registry);
    tokio::spawn(actor.with_deadline_floor(Duration::ZERO).run());
    handle.ensure_running("g").await.unwrap();

    let call = || {
        let h = handle.clone();
        tokio::spawn(async move { h.call_tool("g", params()).await })
    };
    let t0 = Instant::now();
    let mut tasks: Vec<_> = (0..3).map(|_| call()).collect();
    while fake.calls.load(Ordering::SeqCst) < 3 {
        assert!(t0.elapsed() < Duration::from_secs(2), "the three slots never filled");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    set_ceiling(1).await;
    // The queued calls must end while still queued, before any slot frees up.
    for t in (0..2).map(|_| call()).collect::<Vec<_>>() {
        let res = tokio::time::timeout(Duration::from_secs(15), t)
            .await
            .expect("queued call outlived its deadline")
            .unwrap()
            .unwrap();
        assert!(format!("{res:?}").contains("GUILD_DEADLINE"), "{res:?}");
    }
    assert!(t0.elapsed() < Duration::from_millis(4500), "waited for a slot: {:?}", t0.elapsed());
    for t in tasks {
        let res = tokio::time::timeout(Duration::from_secs(15), t)
            .await
            .expect("call outlived its deadline")
            .unwrap()
            .unwrap();
        assert!(res.is_error.unwrap_or(false));
        assert!(format!("{res:?}").contains("GUILD_DEADLINE"), "{res:?}");
    }
    assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 3, "a call past its deadline was retried");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_deadline_covers_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::from_secs(20)).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    {
        let mut reg = registry.write().await;
        reg.timeouts.tool_call_secs = 1;
        reg.timeouts.handshake_secs = 1;
    }
    let (actor, handle) = actor_for(&registry);
    tokio::spawn(actor.with_deadline_floor(Duration::ZERO).run());

    let res = tokio::time::timeout(Duration::from_secs(10), handle.call_tool("g", params()))
        .await
        .expect("the start ignored the deadline")
        .unwrap();
    assert!(format!("{res:?}").contains("GUILD_DEADLINE"), "{res:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_deadline_covers_a_queue_that_never_moves() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::ZERO).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    {
        let mut reg = registry.write().await;
        reg.timeouts.tool_call_secs = 1;
        reg.timeouts.handshake_secs = 1;
    }
    let (actor, handle) = actor_for(&registry);
    tokio::spawn(actor.with_deadline_floor(Duration::ZERO).run());
    handle.ensure_running("g").await.unwrap();

    // Held outside the actor: only the wait for a slot can end this call.
    let slots = registry.read().await.guilds["g"].get_semaphore();
    let _held = slots.acquire_many(3).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(10), handle.call_tool("g", params()))
        .await
        .expect("the queue ignored the deadline")
        .unwrap();
    assert!(format!("{res:?}").contains("GUILD_DEADLINE"), "{res:?}");
}

async fn direct(registry: &Arc<RwLock<GuildRegistry>>) -> rmcp::model::CallToolResult {
    registry.read().await.guilds["g"].call_tool_readonly(params()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_calls_share_the_cap_with_the_actor() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::ZERO).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    let handle = run_actor(registry.clone());
    handle.ensure_running("g").await.unwrap();

    let via_actor: Vec<_> = (0..40)
        .map(|_| {
            let h = handle.clone();
            tokio::spawn(async move { h.call_tool("g", params()).await.is_ok() })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let straight: Vec<_> = (0..30)
        .map(|_| {
            let r = registry.clone();
            tokio::spawn(async move { !direct(&r).await.is_error.unwrap_or(false) })
        })
        .collect();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(straight.iter().filter(|t| t.is_finished()).count(), 6);
    fake.release();
    let mut ok = 0;
    for t in via_actor.into_iter().chain(straight) {
        ok += usize::from(t.await.unwrap());
    }
    assert_eq!(ok, 64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_calls_have_a_total_budget() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::ZERO).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    registry.write().await.ensure_guild_running("g").await.unwrap();
    let slots = {
        let mut reg = registry.write().await;
        let guild = reg.guilds.get_mut("g").unwrap();
        // The configured ceiling reaches the guild at spawn.
        assert_eq!(guild.call_budget, Duration::from_secs(3600 * 2 + 120));
        guild.call_budget = Duration::from_secs(1);
        guild.get_semaphore()
    };
    let limit = Duration::from_secs(10);

    // Execution that never ends.
    let res = tokio::time::timeout(limit, direct(&registry)).await.expect("execution unbounded");
    assert!(format!("{res:?}").contains("GUILD_DEADLINE"), "{res:?}");
    // A queue that never moves.
    let _held = slots.acquire_many(3).await.unwrap();
    let res = tokio::time::timeout(limit, direct(&registry)).await.expect("queue unbounded");
    assert!(format!("{res:?}").contains("GUILD_DEADLINE"), "{res:?}");
}

async fn server(registry: Arc<RwLock<GuildRegistry>>) -> crate::transport::server::TylluanServer {
    use crate::memory::{agent_nodes::AgentNodeRouter, mailbox::Mailbox, silva::SilvaDB};
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let silva = Arc::new(SilvaDB::in_memory().await.unwrap());
    let doctor = Arc::new(crate::doctor::Doctor::new(
        registry.clone(),
        silva.clone(),
        Arc::new(std::sync::Mutex::new(crate::curriculum::CurriculumLearner::new_in_memory(5).unwrap())),
    ));
    crate::transport::server::TylluanServer::new(
        registry,
        Arc::new(crate::router::matcher::GuildMatcher::new(crate::router::catalog::builtin_catalog())),
        silva,
        Arc::new(Mailbox::in_memory().await.unwrap()),
        doctor,
        AgentNodeRouter::new(tx),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_tools_start_guilds_without_the_registry_lock() {
    for (tool, args) in [
        ("request_guild", serde_json::json!({"query": "g"})),
        ("tylluan_do", serde_json::json!({"intent": "run t", "guild": "g"})),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(Duration::from_secs(3)).await;
        fake.release();
        let registry = registry_with(dir.path(), &fake.url, &["g"]);
        let server = server(registry.clone()).await;
        let call = tokio::spawn(async move {
            crate::transport::http::auth::Principal::internal()
                .scope(server.handle_kernel_tool(tool, args.as_object().cloned()))
                .await
        });
        let inits = fake.inits.clone();
        until(tool, || inits.load(Ordering::SeqCst) == 1 || call.is_finished()).await;
        if inits.load(Ordering::SeqCst) == 0 {
            panic!("{tool} never started the guild: {:?}", call.await);
        }
        let t0 = Instant::now();
        drop(registry.write().await);
        assert!(t0.elapsed() < Duration::from_secs(1), "{tool} held the registry {:?}", t0.elapsed());
        call.await.unwrap().unwrap();
    }
}

/// The think synthesis path needs a matched guild and memory to run; pin it
/// and the other two call sites at the source.
#[test]
fn no_mcp_path_starts_a_guild_under_the_write_lock() {
    for src in [
        include_str!("../transport/server/handlers.rs"),
        include_str!("../transport/server/handler_think.rs"),
        include_str!("../transport/server/handler_do/prepare.rs"),
        include_str!("../main.rs"),
        include_str!("../doctor/mod.rs"),
    ] {
        assert!(!src.contains(".write().await.ensure_guild_running"));
        assert!(!src.contains("reg.ensure_guild_running("));
        assert!(src.contains("ensure_guild_running_shared("));
    }
}

/// The HTTP handlers must not park a runtime thread on inference, and `/embed`
/// stores nothing, so its wait is bounded.
#[test]
fn http_handlers_embed_off_the_runtime() {
    let src = include_str!("../transport/http/api_v1/mod.rs");
    assert!(src.contains("worker.embed_bounded(&req.text)"));
    assert!(!src.contains("engine.embed("));
}

/// A node written while inference is busy for longer than the limit still gets
/// its sparse signature.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_inference_does_not_cost_a_node_its_vector() {
    use crate::memory::inference_budget::{InferenceBudget, InferenceBudgetConfig};
    use crate::memory::silva::SilvaDB;
    use crate::router::embeddings::SparseEngine;
    let budget = Arc::new(InferenceBudget::new(InferenceBudgetConfig { permits: 1, max_queue_wait_secs: 1 }));
    let db = Arc::new(SilvaDB::in_memory().await.unwrap());
    db.upsert_node("n", "fact", "stored while busy", "{}").await.unwrap();
    db.install_sparse_engine(Arc::new(SparseEngine::fake(budget.clone())));
    let held = budget.acquire_sync().unwrap();
    let d = db.clone();
    let write = tokio::spawn(async move { d.save_embedding("n", &[1.0, 0.0], "m", None).await });
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(!write.is_finished(), "the write gave up on the sparse vector");
    drop(held);
    write.await.unwrap().unwrap();
    let rows: i64 = db
        .conn
        .lock()
        .await
        .query_row("SELECT COUNT(*) FROM node_sparse_embeddings WHERE node_id = 'n'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

fn python_exe() -> String {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let out = std::process::Command::new(python)
        .args(["-c", "import sys;print(sys.executable)"])
        .output()
        .expect("python");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Initialize succeeds, `tools/list` fails, and the server ignores a closed
/// stdin: only a kill ends it.
const NO_TOOLS_SERVER: &str = r#"
import json, os, sys, time
open(sys.argv[1], "w").write(str(os.getpid()))
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    out = {"jsonrpc": "2.0", "id": msg["id"]}
    if msg["method"] == "initialize":
        out["result"] = {"protocolVersion": msg["params"]["protocolVersion"],
                         "capabilities": {"tools": {}},
                         "serverInfo": {"name": "no-tools", "version": "0"}}
    else:
        out["error"] = {"code": -32603, "message": "no tools for you"}
    print(json.dumps(out), flush=True)
time.sleep(60)
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guild_that_fails_tool_discovery_leaves_no_process() {
    let exe = python_exe();
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("no_tools.py");
    let pidfile = dir.path().join("pid");
    std::fs::write(&script, NO_TOOLS_SERVER).unwrap();
    let launcher = GuildLauncher::External {
        command: exe,
        args: vec![script.display().to_string(), pidfile.display().to_string()],
        cwd: None,
        env: None,
        command_sha256: None,
        pin_required: false,
    };
    let mut guild = GuildProcess::new("no_tools", launcher, false, None, 1);
    let err = guild.spawn(&dir.path().to_path_buf(), &Default::default()).await.expect_err("tools/list fails");
    assert!(format!("{err:#}").contains("no tools for you"), "{err:#}");

    let pid = sysinfo::Pid::from_u32(std::fs::read_to_string(&pidfile).unwrap().parse().unwrap());
    let mut sys = sysinfo::System::new();
    until("the discarded server to die", || {
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        sys.process(pid).is_none()
    })
    .await;
}

/// Builds, transcoding and CPU inference have no per-call ceiling: no total
/// budget may cut them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guild_without_ceiling_has_no_total_budget() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::ZERO).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    registry.write().await.ensure_guild_running("g").await.unwrap();
    {
        let mut reg = registry.write().await;
        let guild = reg.guilds.get_mut("g").unwrap();
        guild.tool_timeout = None;
        guild.call_budget = Duration::from_millis(200);
    }
    let (actor, handle) = actor_for(&registry);
    tokio::spawn(actor.with_deadline_floor(Duration::from_millis(200)).run());
    let r = registry.clone();
    let straight = tokio::spawn(async move { direct(&r).await.is_error.unwrap_or(false) });
    let via_actor = tokio::spawn(async move { handle.call_tool("g", params()).await });
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!straight.is_finished() && !via_actor.is_finished(), "a long call was cut");
    fake.release();
    assert!(!straight.await.unwrap());
    assert!(!via_actor.await.unwrap().unwrap().is_error.unwrap_or(false));
    // With a ceiling the default budget is still hours, not minutes.
    assert!(super::guild_process::DEADLINE_FLOOR >= Duration::from_secs(7200));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_made_while_starting_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(Duration::from_secs(1)).await;
    let registry = registry_with(dir.path(), &fake.url, &["g"]);
    let r = registry.clone();
    let start = tokio::spawn(async move { ensure_guild_running_shared(&r, "g").await });
    let inits = fake.inits.clone();
    until("the start", || inits.load(Ordering::SeqCst) == 1).await;
    registry.write().await.guilds.get_mut("g").unwrap().tool_integrity.revoke("t").await;
    start.await.unwrap().unwrap();
    let reg = registry.read().await;
    assert!(reg.guilds["g"].tool_integrity.is_revoked("t"));
    assert!(reg.guilds["g"].tools.iter().all(|t| t.name != "t"));
}

/// Slow to initialize; lives as long as its stdin.
const SLOW_SERVER: &str = r#"
import json, os, sys, time
open(os.path.join(sys.argv[1], str(os.getpid())), "w").close()
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    out = {"jsonrpc": "2.0", "id": msg["id"]}
    if msg["method"] == "initialize":
        time.sleep(1.5)
        out["result"] = {"protocolVersion": msg["params"]["protocolVersion"],
                         "capabilities": {"tools": {}},
                         "serverInfo": {"name": "slow", "version": "0"}}
    else:
        out["result"] = {"tools": []}
    print(json.dumps(out), flush=True)
"#;

/// A start that was stopped must not take the next one down with it: stdio
/// processes are killed by guild name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_start_does_not_kill_its_successor() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("obsolete_start_fixture.py");
    std::fs::write(&script, SLOW_SERVER).unwrap();
    let pids = dir.path().join("pids");
    std::fs::create_dir(&pids).unwrap();
    let launcher = GuildLauncher::External {
        command: python_exe(),
        args: vec![script.display().to_string(), pids.display().to_string()],
        cwd: None,
        env: None,
        command_sha256: None,
        pin_required: false,
    };
    let mut reg = GuildRegistry::new(dir.path().into(), 300, Default::default(), 3);
    reg.guilds.insert(
        "obsolete_start_fixture".into(),
        GuildProcess::new("obsolete_start_fixture", launcher, false, None, 1),
    );
    let registry = Arc::new(RwLock::new(reg));
    let start = |r: Arc<RwLock<GuildRegistry>>| {
        tokio::spawn(async move { ensure_guild_running_shared(&r, "obsolete_start_fixture").await })
    };
    let spawned = |n: usize| std::fs::read_dir(&pids).unwrap().count() == n;

    let first = start(registry.clone());
    until("the first process", || spawned(1)).await;
    registry.write().await.guilds.get_mut("obsolete_start_fixture").unwrap().kill().await.unwrap();
    start(registry.clone()).await.unwrap().expect("the second start failed");
    assert!(first.await.unwrap().is_err(), "the stopped start reported success");
    // Room for a late kill by the discarded start.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let alive = std::fs::read_dir(&pids)
        .unwrap()
        .filter(|f| {
            let pid: u32 = f.as_ref().unwrap().file_name().to_string_lossy().parse().unwrap();
            sys.process(sysinfo::Pid::from_u32(pid)).is_some()
        })
        .count();
    assert_eq!(alive, 1, "the live guild lost its process");
    let mut reg = registry.write().await;
    let guild = reg.guilds.get_mut("obsolete_start_fixture").unwrap();
    assert!(guild.is_running());
    guild.kill().await.unwrap();
}
