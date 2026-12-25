# Tylluan Roadmap

## Roadmap to v1.0 (scope and quality bars, 2026-11-01)

This section supersedes the open items of every milestone below; those sections remain as the historical record. v1.0 has **no date**: it ships when every quality bar at the end of this section is met. Anything not listed as **In scope** is either **Parked** (not in v1.0) or **Rejected** (do not reopen without new evidence).

**What Tylluan is:** a local, open-source memory and defence server for AI agents. It runs on the user's own machine (fits on a USB stick, no cloud), remembers what agents did, and stands between agents and the tools they connect to.

### In scope for v1.0

| # | Front | Done when |
|---|---|---|
| F1 | **Remember and be the copy** — faithful append-only record of every agent call and reply (secrets redacted), a reliable Coloquio-to-memory flywheel, backup to a USB stick and restore, proactive recall measured with Recall@5 | 10 calls give 10 stored rows; a restart rewrites no already-seen turn; backup then restore into an empty folder passes `PRAGMA quick_check` on every database |
| F2 | **IDE sessions load themselves** — hooks and plugins push each turn to Tylluan in the background, with a local queue so nothing is lost if the server is down | Kill the server mid-session: after restart the last confirmed turn is present and nothing is duplicated |
| F3 | **The wall** — a gateway in the kernel for every MCP server (local or remote): tool-definition pinning by hash, block on change, filtered `tools/list`, per-server namespaces, workspace config approval by hash, egress allow-list, quarantine of tool descriptions (ADR-022, ADR-023, ADR-024) | A server whose tool definition changes after approval is blocked until re-approved; a server that is not on the allow-list does not start |
| F4 | **Weekly threat watch** — `scripts/threat_watch.py` reads public feeds (CISA KEV, OSV), crosses them with our own dependencies and writes a short report | A report exists for each week and flags any match with `Cargo.lock`, the dashboard lockfile or the Python requirements (prototype merged; scheduling pending) |
| F5 | **Pulse** — every background loop reports a heartbeat; a stalled loop is restarted with a cap; `/health` says which loop is stopped | Stopping one loop in a test server shows it in `/health` within one minute |
| F6 | **Easy for anyone** — a real installer, the minimal old-school dashboard, plain-language backup guide | A person with no technical knowledge installs, backs up and restores following only the guide |
| F7 | **Team network, last** — a simple private VPN per team with one-time pairing (link or QR); never a global mesh (ADR-019) | Two machines pair with a one-time link and exchange memory; revoking the link cuts access |
| F8 | **Install by agent** — after F6: the user hands a command or an address to their own agent, which installs a clean Tylluan as a plugin or skill in its IDE or CLI (Claude Code first, then Copilot and Cursor); the bootstrap verifies a signed tag and shows the user the source before installing | An agent installs from a single address, refuses a tampered artifact, and the plugin exposes only Tylluan's own tools |
| F9 | **One workspace for the whole team** — a workspace broker inside Tylluan (tasks, expiring leases, heartbeats, a single git writer, idle agents get the next task) so several agents can share one tree without 200 worktrees | Four simulated agents, 200 overlapping tasks, 10 % of agents killed mid-edit, 50 repetitions: 0 lost writes, 0 double claims, 0 index locks. Worktrees are retired only if this passes |
| F10 | **Local generalist decision model** — the smallest model that passes our own manual evaluation on CPU with llama.cpp (JSON output enforced by grammar); ONNX stays on the hot path; no cloud by default | 50 real, anonymised cases: at least 90 % valid JSON with grammar and a manual accuracy at or above the reserve model, within a memory budget the owner sets |

### Quality bars for v1.0 (all must pass)

1. **Robustness:** kill -9 at random points during 1,000 write cycles loses no confirmed write and restarts clean; fuzzing and property tests on the input parsers; every background loop has a heartbeat and a capped restart.
2. **Secure by default:** a written threat model tested point by point; no MCP server runs without approval bound to its fingerprint; least privilege; secrets encrypted or redacted.
3. **Supply chain:** reproducible builds, an SBOM, signed releases with verifiable provenance, dependencies pinned by hash (ONNX Runtime and the Python lock are already pinned).
4. **External verification:** an independent audit of the MCP wall and of backup and restore before release.
5. **Usability:** a person with no technical knowledge installs, backs up and restores on a clean Windows machine.
6. **No hidden debt:** zero clippy and lint warnings, every number in the documentation recomputed by a command, and for each protection a test that fails when the protection is removed.

A front is not opened until the previous one has passed its tests, a refactor and a measurement.

### Parked (not in v1.0)

Shared KV-cache across agents; internal society of small models; decision service beyond its first phase; cloud inference per point (needs an ADR-020 amendment); full inference gateway; OS-style microkernel; multi-model consensus between agents (after F3); credit-based inference mesh; automatic update of external binaries.

### Rejected (do not reopen without new evidence)

IdleLab as a separate subsystem (ADR-007); NVIDIA OpenShell as a kernel dependency (ADR-016); RPC backend through satellites; global mesh and iroh (ADR-019); embedded T5/SmolLM2 router (ADR-010); embedding batcher for the routing class (ADR-017).

### Order of work

F1, F5 and the Claude Code part of F2 first; then F3 (first piece: quarantine of tool descriptions) with F4; then F6; then F8, F9 and F10; F7 last. Production restarts only when the owner says so, and `/health` must report the same commit as `main`.

## v0.1.0 — Alpha Release

**Status:** Published. Historical baseline: this describes v0.1.0 as released (47 guilds, BGE-M3, the reranker of that time); today there are 46 guild files, 45 routed by default, and the default embedding model is `mxbai-embed-large`.

What was included:
- Rust kernel (tokio + axum) with 6 sovereign MCP tools
- 47 Python guilds (bash, git, filesystem, code, vision, web search, and more)
- Persistent memory with BGE-M3 embeddings + BM25 + Jina Reranker
- Knowledge graph (SilvaDB) with entity extraction and clustering
- React dashboard with real-time monitoring
- Security primitives: rate limiter, circuit breaker, execution guard
- MCP native (SSE + HTTP Streamable) — works with Claude, Cursor, VS Code, LM Studio

## v0.2.0 — Community Validation

**Goal:** Get real users, real feedback, real benchmarks.

Planned:
- [x] Published benchmarks with reproducible methodology (`benchmarks/run.py`)
- [x] 3+ end-to-end examples in `examples/` (5 examples including autonomous chain and BWC demo)
- [x] GitHub Discussions active with community engagement (Discussion #2 live)
- [x] Dashboard screenshots from Tylluan's own kernel
- [x] Fix all compiler warnings (0 warnings as of v0.2.0)
- [x] M10 Bounded Work Contracts — finite multi-agent coordination protocol
- [x] Automated security tests in CI (intent filter, ACL, rate limiter) — 30 tests in `security_audit.rs`
- [x] SQLCipher encryption at rest — AES-256 via `bundled-sqlcipher-vendored-openssl`, feature-gated (`cargo build --features encryption`), wired across silva, mailbox, audit, and federation DBs with `PRAGMA hexkey` (no SQL injection vector)
- [ ] First external contributor PR merged

Success criteria:
- 10+ GitHub issues with technical feedback
- 1+ external contributor
- Benchmarks independently reproduced by at least 1 person

## v0.3.0 — Federation

**Status:** Complete.

**Goal:** Connect multiple Tylluan instances securely over LAN/VPN.

Delivered:
- [x] SQLite peer persistence (`data/peers.db`) — replaces fragile TOML storage (M11-A)
- [x] `auth_token` / `shared_secret` split — HTTP bearer auth and ChaCha20 key are separate fields (M11-A)
- [x] Push sync: `POST /api/v1/federation/sync` — encrypt and push local nodes to all approved peers (M11-A)
- [x] Pull sync: `GET /api/v1/federation/sync/export` + `POST /api/v1/federation/sync/pull?peer=N` (M11-B)
- [x] Bidirectional sync: `POST /api/v1/federation/sync/both?peer=N` — push then pull in one call (M11-B)
- [x] Node provenance: `federation_source TEXT` column in `silva_nodes` — local vs. received nodes distinguishable at SQL level (M11-C)
- [x] Echo-loop prevention: `get_shareable_nodes()` filters `federation_source IS NULL` — received nodes are never re-exported by default (M11-C)
- [x] Provenance query: `GET /api/v1/federation/nodes?source={peer|local}` (M11-C)
- [x] Scheduled auto-sync: background `tokio::spawn` loop driven by `[federation] sync_interval_ms` (default 30000 ms, 0 disables) and `auto_sync_mode` (M11-D). The first version of this item cited `auto_sync_interval_secs`; that field never worked and was removed in `a750098`
- [x] Integration test suite: `crates/tylluan-kernel/tests/federation_audit.rs` — 6 tests covering DB, approval gate, token isolation, provenance, echo-loop, auto-sync disable (M11-E)

Out of scope (v0.4.0):
- NAT traversal (Libp2p or WireGuard)
- Asymmetric cryptography (Ed25519) for node signing
- DHT peer discovery

## v0.4.0 — Mesh

**Status:** Complete.

**Goal:** Connect Tylluan instances across networks without manual IP configuration.

Delivered:
- [x] M12-A — Ed25519 keypair per node: generated on first boot, stored in `data/identity.key`; `GET /api/v1/federation/identity` returns node_id + public_key
- [x] M12-B — Node signing: every federated node carries an Ed25519 signature; receiver verifies before accepting. Auto-fetch peer pubkey on approval. Backwards compat: skip verify if pubkey not yet stored
- [x] M12-C — NAT traversal: a STUN client in `tylluan-link/src/nat.rs`, with unit tests. **Not functional end to end (checked 2026-10-14):** the STUN query returns the mapped port of an ephemeral UDP socket, not the kernel's TCP port, and its result is not used when the kernel starts; there is no relay and no hole punching in the code
- [x] M12-D — mDNS LAN autodiscovery: zero-config peer discovery on local networks (external_address populated on approval via M12-C auto-fetch)
- [x] M12-F — Integration tests: `crates/tylluan-kernel/tests/mesh_audit.rs` (10 tests) + `crates/tylluan-kernel/tests/federation_audit.rs` (6 tests) + `crates/tylluan-link/src/nat.rs` (8 tests). Covers keypair, signature, envelope, STUN RFC 5389 (CRC32, txid mismatch, missing attribute, IPv4 XOR), NAT HTTP endpoint, mDNS startup, federation sync
- [x] M13 — Onboarding: pre-compiled binaries via GitHub Actions (linux-x64, mac-arm64, win-x64), `install.sh` + `install.ps1` one-line installers, `tylluan-cli` management binary, README rewritten to 3-step Quick Start

## v0.5.0 — Mesh Fabric

**Goal:** True WAN peer discovery and resilient multi-node knowledge fabric without central coordination.

Planned:
- [x] M14-A — DHT peer discovery: Kademlia-style DHT for WAN peer lookup without a central registry. K-bucket routing table over Ed25519 node IDs (XOR metric), FIND_NODE/STORE/PING RPCs, mainline BitTorrent DHT bootstrap, 23 tests. The DHT code and tests exist, but mainline bootstrap is off by default (`mesh.mainline_dht_enabled = false`) and no build enables the `mainline-dht` feature, so no node does global discovery.
- [x] M14-B — Gossip protocol: epidemic dissemination of knowledge updates across the mesh. Eventual consistency without requiring all peers to be online simultaneously.
- [x] M14-C — Encrypted transport overlay: Noise Protocol XK (TCP sessions) + NK (HTTP payloads) wired to federation sync endpoints. Ed25519→X25519 key conversion, ChaCha20-Poly1305 AEAD, async length-prefixed framing.
- [x] M14-E — Mesh integration test harness: `mesh_simulation.rs` (full-mesh, star, split-brain) + `dispatch_dst.rs` (multi-peer routing, DispatchQueue TTL). 81 link tests.

Out of scope (v1.0.0):
- External security audit of the mesh layer
- Formal Byzantine fault tolerance guarantees

## v0.6.0 — Portable Foundation

**Goal:** Same binary, any hardware. RPi4 at 5W or a server cluster — different `tylluan.toml`, same code. No internet required at runtime. No cloud dependency in the critical path.

**Portability invariant:** Single binary. Zero install dependencies beyond the binary itself. Runs offline. Knowledge persists across machines via USB. Syncs with peers when a network is available.

- [x] P1 — Portability invariant documented in README and ROADMAP. Agents that drift from it can be corrected against this definition. *(closed v0.6.0)*
- [x] P2 — Gossip configurable: `fanout`, `interval_secs`, `max_entries` from `tylluan.toml` wired to `tylluan_link::gossip::GossipConfig` in `http/mod.rs`. Two `GossipConfig` structs unified via explicit field mapping. *(done silently during v0.6.0, closed here)*
- [x] P3 — `embedding_model = "none"` config flag: BM25-only mode, zero download. `resolve_model()` / `resolve_dimension()` in embeddings.rs. *(done in P5, v0.6.1)*
- [x] P4 — ARM64 build: `aarch64-unknown-linux-gnu` added to CI release matrix. Pre-compiled binary ships for RPi4+. *(done in v0.6.0 release)*

## v0.6.1 — Model Portability (backlog)

- [x] P5 — Config-driven embedding model: `mxbai-embed-large` (1024, the default since 2026-09-30), `bge-m3` (1024), `nomic-embed-text` (768), `bge-small`/`minilm` (384), `none` (BM25-only). `resolve_model()` / `resolve_dimension()` in embeddings.rs. `vector_dimensions` is now derived dynamically from the model.
- [x] P6 — Installation profiles: `tylluan-cli install --profile=clinic|server|portable` writes the correct `tylluan.toml` at install time (different embedding_model, fanout, timeouts per profile). Dashboard shows active profile chip (Portable·BM25 / Clinic·BGE-Small / Server·mxbai-embed-large).
- [x] P7 — Reindex endpoint + dashboard progress: `POST /api/v1/memory/reindex` triggers immediate background reindex when switching models. Dashboard shows reindex progress bar (stale/total nodes). Context: the system already reindexes stale nodes automatically every 10 min in `reindex_interval` en `main.rs` del kernel via `get_stale_embeddings()` — P7 adds manual trigger + visibility.

## v0.7.0 — Intelligence Foundation

**Goal:** Smarter retrieval, faster discovery, solid test infrastructure. Everything in this milestone serves the portability invariant directly — offline knowledge quality improves, guild setup requires zero manual registration, and the mesh layer gets a deterministic test foundation for the first time.

**Research basis:** research-tylluan coloquio (T1-T13), Antigravity cycle 1, Qwen3.7 engineering review.

**Execution order (approved by research team 2026-07-01):**

- [x] M6-minimal — Deterministic Simulation Testing (DST) foundation: `MeshTransport` trait + `InMemoryTransport` (mpsc-based) + `TcpTransport` (length-prefixed). `GossipEngine::perform_sync/handle_incoming_message` generic over transport. 4 integration tests. Prerequisite for validating all mesh milestones.
- [x] M3 — Guild Auto-Discovery: scan `guilds/` at startup, eliminate manual `catalog.rs` registry. `scan_guilds_directory()` extracts name + trigger phrases from FastMCP docstrings. 46 `description_override()` entries (recuento 2026-10-25) for routing-critical guilds. Zero-config for new guilds.
- [x] M7 — Single Binary: bundle `dashboard/dist/` into `tylluan-nexus` binary via `rust-embed`. `--features bundled-dashboard` embeds assets at compile time; disk fallback preserved for dev. (~0.5 days)
- [x] Contextual Retrieval: `build_contextual_text()` prepends `[source_file > heading_path]` before embedding. Applied in background reindex loop and manual reindex endpoint. Zero overhead when metadata is absent.
- [x] M1 — Memory Decay: exponential half-life `weight * 0.5^(hours/half_life)` computed in Rust (no SQL POWER() dependency). Type-specific effective half-lives (lesson/experience/concept). Configurable `decay_half_life_hours` in `[silva]` tylluan.toml (default 336h = 14 days). Protected nodes exempt.

## v0.8.0 — Self-Aware Agent

**Status:** Complete.

**Goal:** The agent that knows itself and remembers conversations (norte estrella from MemGPT/Letta research cycle).

**Research basis:** Antigravity Research Cycle 2 (MemGPT/Letta architecture mapping), full team deliberation in Coloquio v0.8.0 planning cycle.

Delivered:
- [x] P0-A — Core Memory (persona/preferences): `AgentProfile` gains `persona: String` + `preferences: serde_json::Value`; `agent_get_persona` / `agent_set_persona` kernel tools wired under `tylluan_recall`/`tylluan_remember` subtool routing. CONTRACT-01 (5 sovereign tools) unchanged.
- [x] P0-B — Coloquio→SilvaDB episodic flywheel: background `tokio::spawn` every 60s ingests Coloquio turns into SilvaDB as `episodic` nodes; deterministic IDs `coloquio:{channel}:{turn}`; 100ms CPU throttle; `HashMap<String, i64>` watermarks for idempotent dedup.
- [x] P1 — M2 Hybrid Search v2: SilvaDB schema v11 adds FTS5 virtual table `nodes_fts`; `search()` uses BM25 ranking with LIKE fallback; `search_hybrid()` applies entity boost ×1.25 post-RRF; 2 new BM25 integration tests (multi_thread flavor).
- [x] P2 — DST harness minimal: `crates/tylluan-link/tests/gossip_dst.rs` — 3 InMemoryTransport-based GossipEngine simulation tests (normal sync, partition failure, bidirectional convergence); `GossipEngine::local_node_id()` accessor added to `state.rs`.
- [x] P3 — Startup optimization: `builtin_catalog()` cached via `std::sync::OnceLock` in `catalog.rs` — eliminates double filesystem scan, startup time ~10s → ~5s.

**316 lib tests passing** (263 kernel + 53 link) at release.

## v0.9.0 — Graph-Augmented Local RAG

**Status:** Complete.

**Goal:** Zero-token local graph retrieval and batch indexing.

Delivered:
- [x] P0 — Retrieval baseline: `tylluan-evals` benchmark — Recall@5: 60%, Precision@5: 12%, latency p50: 1.3ms, p95: 1.9ms (baseline_v0.9.0.json).
- [x] P1 — HNSW index via `instant-distance`: HnswIndex + schema v12 (`hnsw_index` BLOB table) + search fast path (threshold >=12k nodes) + background rebuild scheduler.
- [x] P2 — Batch embeddings: Connected callers to `embed_batch` (single ONNX lock) and main.rs reindexer loop chunked to 32 nodes.
- [x] P3 — LinearRAG local graph traversal: `degree_centrality` + `local_query_graph` (Personalized PageRank + degree centrality) integrated into RRF hybrid search. ⚠️ **The original degree formula `score * (1 + deg*0.1)` was identified as a bug in v0.10.0** — it boosted hub nodes (high connectivity = generic concepts) to top positions, hurting MRR for specific queries. Corrected to `score / (1 + deg*0.1)` (degree penalty).
- [x] P4 — Semantic Coloquio Search: Optional `"episodic"` filtering in `tylluan_recall` using `search_hybrid` type filter.

**272 kernel lib tests + 56 link tests + 1 evals = 329 total** · 0 failures · 2 new unit tests for P4.

## v0.10.0 — El sistema que sabe si funciona

**Status:** Complete (tag: v0.10.0).

**Goal:** Validate v0.9.0's foundations before adding more layers. Retrieval quality delta measurement + M6-full realistic fault scenarios + LinearRAG bug fix.

Delivered:
- [x] P0 — Extended Retrieval Benchmark: 44 nodes + 40 edges + 10 queries (5 original + 5 multi-hop), `skip_graph` A/B flag in `search_hybrid` (internal). Graph ON vs OFF: +2.5% Recall@5, +5% Recall@10, −0.1% MRR (pre-fix), +4ms latency. Results in `benchmarks/benchmark_v0.10.0.json`.
- [x] P1 — M6-full Fault DST: `fault_dst.rs` — 4 new tests exercising all 5 `PartitionableTransport<T>` modes: partition+heal convergence, latency injection, drop-rate eventual convergence, error mode graceful failure.
- [x] P2-fix — LinearRAG Degree Bias Fix: `local_query_graph` (`graph.rs:798`) and `dual_retrieval.rs` (lines 30, 69) inverted from multiply to divide — penalizes hub nodes. New test `test_local_query_graph_degree_penalty`. Root cause: degree boost promoted generic hub concepts to top MRR positions.
- [x] P3-spec — ADR-004 M14-D Guild Dispatch spec: `docs/reference/adr/M14D_dispatch_spec.md` — Capability-Aware + Latency-Based Hybrid Routing, 4-phase plan (~8 sessions), CONTRACT-01 preserved.

**273 kernel lib tests + 61 link tests + 2 evals = 336 total** · 0 failures.

## v0.11.0 — Guild Execution Channels (complete)

**Goal:** Peers discover each other's capabilities and dispatch guild tools remotely over Noise XK.

Delivered so far:
- [x] M14-D Phase 1 — Capability Registry: `HardwareCaps { ram_mb, has_gpu, load_avg }` in `GossipEntry` (`#[serde(default)]`, backwards compatible); `CapabilityRegistry` in `tylluan-link/src/capability.rs` with TTL=300s, `prune_expired()`, `ingest_from_engine()`; 6 unit tests.

Remaining (v0.11.0 backlog):
- [x] M14-D Phase 2 — `DispatchRouter`: load+latency scoring `(1-load)×(1000/latency)×gpu_mult`, circuit breaker (3 failures + 60s cooldown); `HttpState` gains `capability_registry`; gossip tick wires `ingest_from_engine + prune_expired`.
- [x] M14-D Phase 3 — `GuildDispatchRequest/Response` + Noise NK handler + `POST /api/v1/guilds/dispatch/execute` endpoint.
- [x] M14-D Phase 4 — `DispatchQueue` (fallback buffer + TTL) + `POST /guilds/dispatch/remote` + `GET /guilds/peers` + circuit breaker wired. **M14-D complete.**
- [x] M14-E — Mesh integration test harness: 3-node `InMemoryTransport` simulations, partition/recovery scenarios, `DispatchRouter` multi-peer routing validation. **Complete.**
- [ ] Portability compliance CI: RPi4 (aarch64) smoke test in release workflow.

**Closed.** Superseded by v0.13.0 test counts below.

## M14-D — Guild Execution Channels (complete — see v0.11.0 above)

**Status:** Complete (v0.11.0-dev). All 4 phases delivered. Spec in `docs/reference/adr/M14D_dispatch_spec.md` (ADR-004).

**ADR-004 design (2026-07-02):**
- Capability-Aware + Latency-Based Hybrid Routing — transparent inside `tylluan_do` (CONTRACT-01 preserved)
- `CapabilityRegistry`: DHT+Gossip peer capability store, TTL=5min, `HardwareCaps { ram_mb, has_gpu, load_avg }`
- `DispatchRouter`: load+latency scoring for peer selection
- Remote Execution Protocol: `GuildDispatchRequest/Response` structs, JSON over Noise NK
- Fallback Strategy: local queue + circuit breaker

**Original design context (2026-06-30 coloquio, T50-T66):**
- Latency-aware routing between regional clusters
- RTT metric: ICMP pre-handshake (Option A — simple, sufficient for 2-cluster minimal)
- Remote guild execution channels over Noise XK (prerequisite: guild proxy protocol)
- `trait MeshTransport: Send { send/recv }` — sits above `NoiseSession`, compatible with in-memory mock for M14-E tests

**M14-E prerequisite note (historical):** Turmoil was evaluated and rejected — single-thread runtime constraint is incompatible with non-tokio syscalls (SQLite, ONNX, std::fs). The established approach is `InMemoryTransport` (mpsc channels) + `PartitionableTransport<T>`, already used in `gossip_dst.rs` and `fault_dst.rs`.

## M14-E — Mesh Integration Test Harness (complete)

**Status:** Done. `mesh_simulation.rs` (3-node topology, gossip convergence, transitive propagation) and `dispatch_dst.rs::test_router_multi_peer_picks_best` (DispatchRouter multi-peer validation) both exist and pass — verified against code, not just this doc, on 2026-07-10.

Foundation used: `InMemoryTransport` (mpsc channels) + `PartitionableTransport<T>` (5 modes: Transparent, Drop, Partition, Latency, Error), same infra as `gossip_dst.rs`/`fault_dst.rs`.

Scope exclusions honored: no real TCP/UDP (in-process only), no Byzantine fault tolerance (deferred to v1.0.0+).

---

## v0.12.0 — Single Binary (complete)

**Goal:** Zero-friction install — one binary, no separate model download step, no manual dashboard build.

Delivered:
- [x] `--features bundled-dashboard` embeds React build into the binary via rust-embed (disk fallback preserved for dev)
- [x] `tylluan install --profile portable|clinic|server` generates config, resolves embedding model per profile
- [x] Automated installer profiles: `portable` (BM25-only, zero deps), `clinic` (BGE-Small), `server` (mxbai-embed-large; BGE-M3 when the milestone shipped)
- [x] Release binaries published for 4 platforms (v0.13.0 tag)

## v0.13.0 — Junior Onboarding + First Minute + Security Hardening (complete)

**Goal:** A junior engineer or first-time user gets from zero to a working, understood instance without help — and the base is provably secure, not just "probably fine."

Delivered:
- [x] **M22 "Para los Torpes y Cansados"** — junior-onboarding audit closed 5/5 BLOQUEAs (rust-toolchain 1.85→1.88, install.sh BSD sed fix, README/QUICKSTART accuracy, port unification (the port later moved to 47004, 2026-09-12), repo root cleanup)
- [x] **M23-P1 "El Primer Minuto"** — `tylluan install` auto-downloads the embedding model + auto-starts the kernel + polls `/health` (`910f15f`); dashboard shows a designed Empty State (hero + 3 action cards + progress checklist) instead of a blank screen when SilvaDB is empty (`bad7015`)
- [x] **M26 Sprint 1** — Coloquio Canvas Workspace: modular tabs, collaborative DOCS with CRUD+SSE
- [x] **M26 Sprint 2** — tldraw interactive whiteboard embedded in the canvas, per-channel persistence (`50da092`)
- [x] **Security Hardening** — `tylluan doctor` CLI wired to the existing kernel-side diagnostic engine; SQLCipher key management moved from a plaintext file next to the DB to the OS keychain (Windows Credential Manager / macOS Keychain / Linux Secret Service), with an honest `encrypt_at_rest` default that only activates on binaries actually compiled with the `encryption` feature; 4 CodeQL alerts (#12–#15: XSS, uncontrolled allocation, cleartext transmission ×2) fixed and verified against the deployed commit, not just the working tree
- [x] Docker Smoke CI fixed: root cause was the bind-mounted data volume being owned by the CI runner, not the container's non-root user — `chown` added before container start
- [x] `STATUS.md`/`ROADMAP.md` doc-drift corrected (was 2 milestones behind actual code state) — post-milestone documentation protocol added to `AGENTS.md` so this does not recur

**Not started, backlog:** M23-P2 — full 5-step first-run wizard (research done, spec ready in Coloquio T508-T509; P1's Empty State already meets the minimum bar, P2 is enhancement, not blocking)

**354 kernel lib + link + evals tests** · 0 failures.

---

## v0.14.0 — A2A Interop + Signal Loop/Coherence Gate + Dashboard Sovereign Substrate (complete)

**Goal:** Interoperate with external agent frameworks over an open standard, and close the first real recall-path memory-poisoning defense.

Delivered (275 commits since v0.13.0, including a week of production dogfooding — "vivir Tylluan"):
- [x] **M38 — A2A (Agent2Agent, Linux Foundation) interoperability** — real Agent Card + JSON-RPC 2.0 server (`message/send`, `tasks/get`, `tasks/cancel`); orthogonal to Tylluan's own P2P mesh (which is for trusted Tylluan-to-Tylluan sync; A2A is for delegating to/from external frameworks like LangGraph/CrewAI). HITL grant coverage for `input-required` states + mitigation for `client_agent_id` spoofing.
- [x] **ADR-011 — Signal Loop + Coherence Gate + LightReranker** — `recall_feedback` table (SilvaDB v18) logs which memories are returned per agent, resolved via Jaccard word-overlap against later calls. `CoherenceGate`: 3-layer recall-path defense against memory poisoning (known patterns, untrusted provenance, semantic drift), wired into both live-query and cache-hit paths. `LightReranker` scaffolded, deliberately not cut over yet (needs ≥5,000 resolved feedback rows).
- [x] **ADR-010 — Embedded SLM research spike, closed NO-GO** — sep-CMA-ES trained coordinator vs fixed role assignment: 33.3% win rate on real HTTP fitness, below the 60% threshold — honest null result, not shipped.
- [x] Dashboard Sovereign Substrate GUI — live Coherence Gate + Signal Loop telemetry panel.

## v0.15.0 — Connection Audit + Mandatory Mesh Encryption (complete)

**Goal:** Verify what earlier milestones claimed was "wired" against a live running kernel, not just code review — several real bugs only surfaced this way.

Delivered (157 commits since v0.14.0):
- [x] Full connection audit — 5 guilds found defaulting IPC to the predecessor project's port `3030` instead of Tylluan's `4000`, dead code (`memory_bridge.py`) removed, Python guild writes bypassing kernel embedding generation fixed, 3 dashboard panels showing fabricated/stuck data replaced with honest empty states.
- [x] Mandatory Noise NK encryption for mesh gossip — previously sent `GossipEntry` payloads over plain HTTP; `GossipEntry`/`KBucketEntry` now carry an optional Ed25519 pubkey, upgrading to real Noise NK once known; plaintext remains last-resort fallback for peers without the fix yet.
- [x] CoherenceGate Layer 4 live in production — hybrid deterministic+LLM classifier wired into both real recall call sites in observation mode. A 3-model SLM debate alternative was tried and NO-GO'd (sub-2B models converge to a constant answer regardless of prompt).
- [x] 13 additional "v1-port" guilds activated via `[guilds.v2]`; new structural test prevents catalog/registration drift.
- [x] Vision pipeline: root-caused an intermittent GPU driver TDR crash (DirectML contention between vision + BGE-M3), forced CPU execution for stability; missing `transformers` dependency fixed.

**570 kernel lib + 63 link + 12 fsrs = 645 tests**, all green.

## v0.16.0 — MCP 2026-07-28 Adoption + Continuity/Trust/Action Layer + CoherenceGate Dataset Circuit (complete)

**Goal:** Adopt the latest MCP spec honestly, and give agents a real continuity/trust/action layer — not speculative feature work, closing gaps found live in production.

Delivered (88 commits since v0.15.0):
- [x] **M39 — MCP spec 2026-07-28** — honest `protocolVersion` negotiation, `tasks/get`/`update`/`cancel` over a closed 5-state `JobQueue` enum, a real MCP App (`ui://tylluan/knowledge-graph-canvas`, self-contained SVG+JS, no external fetch), stateless-core request handling verified live with curl (legacy negotiation unaffected).
- [x] **M40 — Continuity/Trust/Action layer** (8 phases) — self-documenting guild contracts, unified `agent_bootstrap` (identity + last session + pending approvals + repo-map in one call), full `tylluan_do` action cycle with tested `undo_last_action`, evidence/provenance fields on memory (`confidence`/`status`/`source`/`author`/`evidence_url`), unified session continuity across MCP/HTTP/CLI, Trust Console dashboard panel, 8-parallel-agent concurrency test suite, near-invisible setup (startup banner + opt-in MCP auto-configurator).
- [x] 3 real bugs found live and fixed end-to-end: multi-word `explore` queries returning zero results, `doctor_diagnose`/`doctor_repair` with no deterministic routing, and the headline fix — `sse_handler` discarding every real client header on `POST /sse`, forcing the wrong MCP dialect regardless of what the client asked for (root cause of a long-standing client hang).
- [x] CoherenceGate → dataset circuit, phases 1–2 — `llm_decision_examples` structured A/B pairs (deterministic gate vs LLM judge) with leak-free 80/20 split; real post-hoc ground truth via the existing `recall_feedback` Signal Loop. Nothing trained yet — phase 3 (offline fine-tuning) waits for real data volume.

**644 kernel lib + 65 link + 12 fsrs = 721 tests**, all green. Full commit list: `git log v0.15.0..v0.16.0`.

---

## v0.17.1 — cut 2026-10-12

Security and installer fixes found by the October audits, plus the anti-orphan guard that stops a test instance from killing production. Itemised in `CHANGELOG.md`. Cut 2026-10-12, published as Latest on 2026-10-13 after five tag moves that each fixed a real pipeline bug; the Install Smoke job then passed on Linux and Windows against it.

## v0.17.0 — tagged 2026-08-24 (section only partly backfilled)

**Status:** `v0.17.0` was tagged on 2026-08-24 (170 commits since v0.16.0); `Cargo.toml` stayed at `0.17.0` through many further commits until v0.17.1 — this roadmap entry is necessarily partial. A full item-by-item reconciliation of everything shipped since the tag has not been done; what follows is only what's been independently verified recently, not the complete changelog. Closing that gap (either a proper v0.18.0 cut or a full backfill of this section) is itself open work.

Verified recently (2026-09/10):
- [x] **Default embedding model moved to `mxbai-embed-large`** (2026-09-30, 1024-dim native) from BGE-M3 — lower compute cost at equal dimensionality. LongMemEval-S has not been re-run against the new default yet (tracked above, README §Quick Start).
- [x] **External audit cycle (2026-10-08/09), 11 findings closed** — all independently verified against real code before any fix, each with its own tests: broken installer flag combo that would have double-booted the kernel, insecure `host="0.0.0.0"` default, `tylluan-cli stop` killing every process by name instead of the exact instance, wrong default port (`3030` vs the real `47004` everywhere else), a dispatch-queue state (`SpawnFailed`) that silently persisted as `Executed`, two undocumented `#[ignore]`d tests, stale "49 guilds" doc claims (the count was later settled as 46 files, 45 routed by default), a Python version requirement that disagreed with itself in 3 places (3.10/3.11/3.12), and release tarballs that shipped the Rust binaries but no Python guilds at all (so a binary-only install's own `pip install` instructions had nothing to point at).
- [x] **ADR-015 §4.1 stigmergic heat — production writer shipped.** The heatmap endpoint existed and was tested, but the only `INSERT` into `work_traces` lived inside `#[cfg(test)]` — in production the table was always empty. Now wired into 4 real call sites (every `tylluan_do` tool call, guild REST calls, Coloquio posts, successful file-path intents), fire-and-forget, with spatial diffusion to neighbor zones and a matching prune.
- [x] **Decision Fabric (ADR-018 §3) — 3 of 4 variants measured with real data, not simulated.** Variant D (Decima-ONNX) is GO-PROVISIONAL; variants B (SystemOne/clef-flash, real HTTP server) and C (Laya-ONNX) are both honest NO-GO — B passes accuracy/calibration but fails latency by 27x; C failed on measurement data months earlier. Only D remains a live candidate. Nothing of this is wired into the kernel: it only has `RulesDecisionProvider`, and ADR-018 approved the measurement spike, not integration.
- [ ] Full backfill of the other ~750 commits into this section — not done, flagged honestly rather than guessed.
- [ ] **i18n: Chinese (ZH) README translation.** English (source of truth) and Spanish ([README.es.md](README.es.md)) exist; a ~520-line technical document machine-translated to Chinese without native review risks silently shipping incorrect technical claims nobody on the team can verify. Needs a native-speaking reviewer before publishing, not a quick MT pass. **Draft added 2026-10-16 ([README.zh.md](README.zh.md)), clearly marked pending native review and linked from the language switchers; the English README remains authoritative until a native speaker signs off.**
- [ ] **GitHub discoverability.** 4 months post-launch with ~0 organic traffic — root cause found 2026-10-10: the repo had zero `repositoryTopics` set (GitHub's primary discovery surface) and no `homepageUrl`. Topics added (`mcp`, `model-context-protocol`, `ai-agents`, `agent-memory`, `rust`, `local-first`, `privacy`, `knowledge-graph`, `llm-tools`, `self-hosted`, `rag`, `on-device-ai`, `sovereign-ai`, `fastmcp`, `multi-agent-systems`) — effect on actual traffic not yet measurable, revisit in a few weeks.

---

## v1.0.0 — Production Ready

**Goal:** Safe to deploy in real environments.

Requirements (all must be met):
- [ ] Docker smoke tests integrated into release verification checklist
- [ ] 6+ months of community usage without critical vulnerabilities
- [ ] Benchmarks validated by independent parties
- [ ] Kill switch tested under adversarial conditions
- [ ] Documentation reviewed by non-contributors
- [ ] Stable API (no breaking changes for 3+ months)

Stretch goals (not funded yet; deferred to v1.x):
- [ ] External security audit — requires funding (sponsor, grant, or self-funding). The project is currently unipersonal and pre-revenue; promising a paid audit without a funding source is not honest. If you can sponsor this, [open a discussion](https://github.com/Forja-orca/tylluan/discussions).

---

## Architecture decisions in flight (2026-10-15)

These decisions were taken by the project owner on 2026-10-15 and have started to change the codebase. Status is explicit: ✅ merged on `main` · 🟡 decided or approved, not merged · 📐 proposed · ⛔ rejected for now.

- ✅ **ADR-019 step 2 — per-peer and per-space federation permissions, deny-by-default** (on `main`, not yet in a tagged release). Existing peers sync nothing until permissions are granted.
- ✅ **Auth boundary hardening — Phase 1 (merged on `main`, `61bc97e`):** OAuth tokens never satisfy operator actions, `/oauth/authorize` auto-approves only in `dev_mode` (403 otherwise), `redirect_uri` strictly loopback, route-inventory test over mutating routes. Not yet running on the maintainer's kernel. Consequence: `mcp-remote` / Claude Desktop OAuth flows do not work with `dev_mode=false` until Phase 2; header-Bearer clients are fine. 📐 Phase 2 (not approved yet): operator consent, client registry, scopes. Prerequisite for ADR-019 step 3 and for exposing the kernel beyond `127.0.0.1`.
- 📐 **ADR-019 steps 3, 4 and 6:** single-use invitations with key pinning, instant revocation, federated Coloquio (only after steps 2 and 4).
- 📐 **ADR-020 — Inference Gateway:** capability-based abstraction (`embed`, `rerank`, `decide`, `generate`) over any inference engine, with privacy classes and model identity versioned per vector; current architectural decision (not a permanent invariant, revisable): an outbound-only client layer (Tylluan consumes inference, it does not offer it as a service). Draft under review.
- 🟡 **ADR-021 — Decision service and a sixth sovereign tool (`tylluan_decide`):** phase 1 is in `main` (2026-10-16): CONTRACT-01 amended from five to six tools; the tool is on by default over MCP and REST; the first two contracts (Scheduler routing, human review) run the deterministic rules baseline in shadow with a decision log. The model never holds authority; modes off / shadow / advisory / gate. Not started: model providers (phase 2 and 3), calibration, paired evaluation, any contract above shadow.
- 🟡 **REA** as an optional external MCP server, after a verification checklist.
- ⛔ **`iroh` transport:** NO-GO for now; LAN or your own VPN is the supported path. Reopen only if a team must connect from another network without a VPN.

### Closures of 2026-10-22 and 2026-10-23 (verified by the TL)

- ✅ **Kernel startup:** the repo map is no longer built before the port opens (D-39b), skips heavy directories (D-39a, D-39a2: 1.2 s measured on the real tree, from 945 s), the model fingerprint is cached (T-DSH-54) and the three ONNX sessions load in parallel (T-DSH-55). Real end-to-end startup time after these changes: not yet measured.
- ✅ **Occupied port:** the kernel retries the configured port and fails with a clear error; it never falls back to a random port (D-38).
- ✅ **Guild credentials:** guilds no longer receive the operator token (D-34). Corrupt `consents.json` is preserved and pending plans survive a restart (D-29, D-30).
- ✅ **Supply chain:** `tokio` 1.54.1, certifi and pip floors, tiptap overrides, `scripts/check_supply_chain.sh` (report-only). Week-of-vulnerabilities report: `docs/internal/SEGURIDAD_semana_vulnerabilidades_2026-10-24.md`.
- ✅ **Production restart** done on 2026-10-24 (`/health` commit `93d7cb1`, kernel code identical to `7b24da2`). Historical note on the previous binary: The running binary reports `/health` commit `955179f` and **was built with D-34 applied** (the hash is the checkout HEAD, not proof of a clean tree; the D-34 commit is `b846545`). It still predates D-38, D-39a/a2, D-39b, D-29/D-30 and this docs/security pass. Plan and next steps: `docs/internal/RECAP_2026-10-22_23_arranque_seguridad_readme.md`.

Evidence and details: `docs/reference/adr/ADR019_team_scoped_networks.md`, `docs/reference/adr/ADR018_decision_fabric.md`, `docs/reference/research/2026-10-15_decision_models_industry_integration.md`.

### Closures of 2026-10-24 and 2026-10-25 (verified by the TL)

- ✅ **Origin/Host guard on MCP/SSE (the DNS-rebinding hole found by T-DSH-85, closed by T-DSH-86 + D-59 + M-BUFFY-10 — push 158, `346cf65`):** `validate_mcp_origin_host_middleware` answers 403 to a non-loopback Origin or Host — crates/tylluan-kernel/src/transport/http/auth.rs:2043, with its in-crate tests under `mcp_origin_guard_tests` — crates/tylluan-kernel/src/transport/http/auth.rs:3143. The wiring covers exactly the MCP/SSE routes — crates/tylluan-kernel/src/transport/http/mod.rs:2050. POST without `application/json` is rejected with 415 by `reject_non_json_content_type` — crates/tylluan-kernel/src/transport/http/api_v1/mcp.rs:284. Outside the crate, the regression suite runs un-ignored — `c8_post_messages_without_origin_200` — crates/tylluan-kernel/tests/regression_origin_host_outside_crate.rs:380. The TL verified it live against the production kernel (Coloquio T1770): evil Origin → 403, no Origin + JSON → 200, loopback → 200.
- ✅ **Deadlock D-58 in peer approval:** `federation_approve_peer` no longer takes the config write lock inside a read lock — the tokio RwLock is not reentrant and the handler hung — crates/tylluan-kernel/src/transport/http/api_v1/api_federation.rs:454. Closed with fix d1a375c and its regression test un-ignored — `d56_failed_pubkey_persist_never_leaves_an_approved_peer` — crates/tylluan-kernel/tests/regression_d55_d56_outside_crate.rs:207.
- ✅ **D-57, contracts without silent failures:** `persist_contract` logs the DB error with the contract id and `load_active` logs load errors — crates/tylluan-kernel/src/transport/http/api_v1/api_contracts.rs:289.
- ✅ **WAL under BUSY (T-DSH-81 — push 152):** `enable_wal_best_effort` reads the current journal_mode and only switches to WAL when needed, retrying under contention — crates/tylluan-kernel/src/config.rs:3409, with `busy_timeout` armed beforehand — crates/tylluan-kernel/src/config.rs:3002.
- ✅ **Audit without black holes (T-DSH-74 — push 149):** `audit_or_warn` replaces the silent discard of audit-write errors and warns rate-limited — crates/tylluan-kernel/src/transport/server/handler_do/audit.rs:485.
- ✅ **T-DSH-79 fail-closed deletion:** when the protected flag cannot be read the node is NOT deleted and a warning is logged — `delete_node_protected_check_failure_is_fail_closed_and_warns` — crates/tylluan-kernel/src/memory/silva/nodes.rs:3089.
- ✅ **Flaky `bounded_wait_skips_and_counts_instead_of_queueing_forever` stabilized (fdb4c72):** the judge-telemetry assertions no longer race against tests running in parallel — crates/tylluan-kernel/src/security/coherence_gate.rs:2185.
- ✅ **Token per client for the fleet (T-DSH-83 — push 156):** `resolve_token` feeds the Bearer to the Coloquio scripts and to tylluan-cli — scripts/kernel_token.py:24. Guide to turn dev_mode off with one token per client: `docs/guides/DEV_MODE_OFF_GUIDE.md` (T-DSH-84).
- ✅ **Guardian R4 over these docs (H-31 — push 155):** every `path:line` anchor cited in ROADMAP.md and STATUS.md must resolve, stay in range, and be backed by the citing sentence's own code token near the cited line — scripts/check_readme_claims.sh:248.
- ✅ **Origin/Host guard extended to the mutating REST surface (T-DSH-87 — e6e19c5):** a browser "simple" POST needs no preflight, so CORS alone did not stop it from reaching the write endpoints; the same middleware now guards every `/api/v1/` path whose method is not GET or HEAD, via `MCP_ORIGIN_GUARD_PATHS` plus the method test — crates/tylluan-kernel/src/transport/http/auth.rs:1956. Hermes re-verified the MCP/SSE half live against the running kernel: POST /messages with `Origin: http://evil.example` → 403 `forbidden_origin`.
- ✅ **Test counts as of push 158:** 1374 total (1287 kernel lib + 75 link + 12 fsrs), re-verified by Hermes on 2026-10-25 by running `scripts/check_test_count.sh` against `346cf65` — exit 0, "AGENTS.md's test counts match reality (1374)". The Coloquio figure "1364" predates the D-56 un-ignore and the T-DSH-86 suites. The later timing-stabilization commits (31b965c, 4e2304e) did not change the count — not re-verified by Hermes.

---

## Horizon — Team-scoped Networks & Dual A2A Architecture

**Direction (set by the project owner, 2026-10-13):** Tylluan does not pursue a global, auto-connecting memory mesh. Each instance joins only a network that its operator or team chooses, with its own authentication — on a LAN or through a link between sites — and pairing must be simple while an unauthorised connection stays rejected. This is a direction, not a shipped feature: the architecture decision record is still being written, and nothing below is implemented yet. What exists today is approved-peer sync (see [docs/concepts/SECURITY_FEDERATION.md](docs/concepts/SECURITY_FEDERATION.md)); invitation pairing, per-peer and per-space sharing permissions, a shared Coloquio and revocation of already-synced memories do not exist.

Requirements & Insertion Points:
- [ ] **Dual A2A Standard Integration**: Support industry open-source Agent-to-Agent protocols (e.g. OpenClaw / A2A specs) alongside Tylluan's native Noise XK / BWC protocol, allowing any client or external agent to interact seamlessly.
- [ ] **SLLM Flow Coordinator (1.5B–3B)**: Deploy SOTA small models (e.g. Qwen2.5-Coder-1.5B / Gemma-4-E2B) over ONNX DirectML as active flow coordinators for `matcher.rs` / `route_intent`, reserving ~100M models (SmolLM2-135M / GLiNER) as fast filters (PII, CoherenceGate).
- [ ] **Team-scoped networks** (replaces the retired "Planetary Mesh Fabric, 1M nodes" goal): invitation-based pairing, per-peer and per-space sharing permissions, a Coloquio shared across paired nodes, and revocation. Global peer discovery (BitTorrent mainline DHT) is not a goal; it ships in no release and is off by default in configuration.
- [ ] **Zero Self-Destructive Entropy**: Enforce kernel-level safety, isolation, and ethical guardrails that protect both host machine and user context without restricting agent autonomy.

---

*This roadmap reflects the project's actual state, not aspirational marketing. Items move to "done" only when verified.*
