# Security Policy — Tylluan o3

## Threat Model

Tylluan is designed as a **localhost-only** sovereign hub. The attack surface is intentionally minimal:

- Listens on `127.0.0.1` only — never `0.0.0.0` in production
- No inbound connections from the internet
- Bearer token auth on all MCP endpoints (disabled only in `dev_mode`)
- Guild subprocesses run with the same OS user as the kernel

## Critical Invariants

### Never ship together
```toml
host = "0.0.0.0"   # LAN-reachable
dev_mode = true     # auth disabled
```
This combination is an unauthenticated LAN RCE. Corrected 2026-08-18 (the
security claims CI gate caught this doc claim never matching real code):
the kernel does **not** refuse to start. `TylluanConfig::validate_security()`
(`config.rs`) logs `warn!("CRITICAL_SECURITY_TRIGGER: ...")` naming the
unsafe host value, then force-overwrites it to `127.0.0.1` and boots
normally -- fail-safe by correction, not fail-closed by refusal. The
warning is real and visible in logs; there is no silent auto-correction.
If you need the kernel to hard-refuse instead, that is not current
behavior and would need its own change.

### Token management
- Bearer token lives in `.tylluan-token` at the project root (`.gitignore`d) for source builds; `~/.tylluan/.tylluan-token` for binary installs
- Backup: copy manually to a secure location outside the repo (e.g. `~/.tylluan/secrets`)
- Never write the token value in tracked files
- To rotate: replace the token and restart the kernel (there is no online-rotation endpoint)

### One authorization frontier: `decide()`

Every agent-facing surface — REST routes, MCP kernel tools (direct,
via `tylluan_do` intents, or via `POST /api/v1/do`), guild tools,
deterministic `tylluan_do` prefixes (`@coloquio`, `@bg:`, …), MCP
`tasks/*` methods, A2A methods, and guild callbacks presenting their
per-guild credential — is translated to one canonical request and
judged by one pure, fail-closed function:
`decide()` in `crates/tylluan-kernel/src/transport/http/auth/decide.rs`.
Identity and role come from the credential, never from the payload;
declaring another agent's bound identity is denied on every surface.
Each surface family has an explicit classification table
(`ROUTE_CLASSES`, `KERNEL_TOOL_CLASSES`, `DO_PREFIX_CLASSES`,
`MCP_METHOD_CLASSES`, `A2A_METHOD_CLASSES`); a new route, tool,
prefix, or method without a table row is denied at runtime and fails
the inventory tests in CI. Resource-level checks (node/task/job
ownership, plan risk and self-approval, federation signatures) remain
as a second lock inside their handlers — never a substitute for the
class gate.

### Effect gate: approval is bound to the exact hash (1.3)

Approving a pending plan or a capability grant requires declaring
`expected_hash` — the SHA-256 `content_hash` of the exact effect shown
in the pending list (guild, tool, author, arguments with secrets
redacted in the preview). No hash, or a hash for a different effect,
denies the approval and leaves the item pending for re-review, on every
surface: MCP `approve_action`, the `tylluan_do` approve intent, and
`POST /api/v1/approvals/{id}/approve` (400 `hash_required`). Consumption
is atomic and single-use: replaying the same approval finds nothing.
Dispatch approvals already required their hash; plans and grants now do
too. Limit: this binds approval to what was listed, it does not judge
whether the effect itself is wise — that stays with the approver, the
risk class, and the self-approval ban.

### Deterministic guardian in the doctor (1.2, first closed sub-block)

`security::guardian` evaluates versioned rules G-01..G-12 as pure
functions over a data snapshot (no clock, no network, no LLM): the same
snapshot yields the same report byte for byte. Since oleada 3 all 12
rules evaluate real sources: route inventory and loaded config
(G-01, G-02, G-06, G-07, G-12), pending plans (G-03), journal tool
uses and hash chain (G-04, G-05), tool consents (G-08), egress
(G-09), recent destructions (G-10) and federation peers plus the
Nebula circle, including receive spaces and revoked/expired members
(G-11). An unreadable source is a named G-07 finding, never silently
green; a rule that cannot run (Cedar error) is listed in
`not_evaluated_rules` by name. Findings appear in `doctor_diagnose` /
`GET /api/v1/doctor` in plain language and degrade the status; the
guardian itself deletes nothing. Bounded self-healing exists, but
only as the separate, operator-switched whitelist described below --
never as a silent side effect of a finding.

Since oleada 5-A the journal stores a redacted summary of the real
tool arguments (`args_summary`: SHA-256 of the arguments plus safe
fields only, 2 KiB cap), chained into the row hash (chain v3), and
G-04 judges the binary allowlist from that evidence instead of the
intent alone; operator switch `[security] journal_args_summary`
(default on). The summary does not store the arguments themselves:
a command field is reduced to its binary token, a URL to its scheme
(`stdio://` to its binary), argument names outside the safe list are
counted, not kept, and booleans are kept only for the declared
allowlist flag. Honest limit: a secret that is itself the binary
token would be stored as that token; that is the G-04 evidence, and
it is why the switch exists. Every guild execution leaves a journal
row: `tylluan_do`, approved plans, direct MCP guild calls, direct
REST guild calls (`/api/v1/guilds/{guild}/tools/{tool}`,
`/api/v1/guilds/{guild}/call/{tool}` and dispatch execute) and
external MCP calls. Rows without a usable summary (older rows, the
switch off, a command field that was not extractable text) are
counted and named in the report as G-04 not evaluated for those
rows -- never silently green, never an invented violation, and
never a permanent degradation. The chain cache is invalidated by a
file fingerprint (size/mtime of the database and its WAL plus the
SQLite header change counter), so editing an already-verified row
is seen at the next diagnose; editing an old row while appending a
new one is bounded by the operator TTL
`[security] audit_chain_cache_ttl_secs` (default 60 s, 0 = always
verify in full; the endpoint verifies without cache). Limits: the
fingerprint is not cryptographic (restoring mtime/size/counter
defeats it until the TTL), and G-04 still follows the declared
capability semantics (a declared exec tool under
`process_execution=false` is not by itself outside its declaration).

Since oleada 5 (block B) the signed watcher and bounded self-healing
are wired in `security::guardian_watch`, with operator switches in
`[security.guardian_watch]`. The watcher (`vigia_firmado =
"encendido"` by default; `"apagado"` stops it and is named, never
sold as verified) exports the guardian state plus a journal summary
read-only, signed with HMAC-SHA256 under a domain-separated subkey
of the existing installation key, to the guardian export file in the data directory; an
async cycle every 15 min verifies the previous export **before**
regenerating it, and an invalid signature (tampering or key
rotation) is a plain-language finding: the file is preserved
untouched as evidence, never overwritten and never reported green.
With no export on disk the status endpoint answers `ok: false`
with state `sin-exportacion` -- no silent green without
verification. Bounded self-healing (`autocuracion = "preguntar"`
by default: it only proposes and repairs on operator confirmation;
`"apagado"` neither proposes nor repairs, not even confirmed;
`"automatica"` is the operator's explicit choice) covers a
reversible whitelist of malformed **derived** state only -- over-open
key-file permissions (Unix 600, mode snapshot masked to `0o777`, the
key itself is never copied and a forged bytes snapshot never
overwrites it), a malformed model-fingerprint cache, and an invalid
signed export (original preserved as evidence) -- each with
snapshot, post-repair verification, exact rollback and a plain
audit log. Real data is never a candidate: memory/databases
(`silva.db`, `peers.db`, the journal, pending plans), orphan rows
inside them, `defense-shell.json` (real incidents/quarantines),
orphan temp files (may be a live write) and Windows ACLs (no exact
rollback with std) are excluded on purpose, because repairing them
would not be safe or reversible.

The operator actions around incidents and the guardian require the
**human** operator (master token in the header or panel session),
not just the operator ACL class: releasing a containment or a
canary quarantine, acknowledging an operator alert, applying or
rolling back self-healing, testing the external alert webhook, and
exporting or verifying the signed guardian export
(`POST /api/v1/security/defense/release`,
`POST /api/v1/security/defense/quarantine/lift`,
`POST /api/v1/security/defense/alerts/ack`,
`POST /api/v1/security/guardian-heal/apply`,
`POST /api/v1/security/guardian-heal/rollback`,
`POST /api/v1/security/defense/webhook/test`,
`GET /api/v1/security/guardian-export`,
`POST /api/v1/security/guardian-export/verify`). The dev bypass and
the IDE stdio agent are operator-class for ACL but they are agents,
so they are denied on those routes even in dev mode; the read-only
status endpoints (`GET /api/v1/security/guardian-watch`,
`GET /api/v1/security/guardian-heal`,
`GET /api/v1/security/defense/incidents`) stay operator-class.

Since oleada 2 the evaluated rules are cross-checked by a second
engine, Cedar (Apache-2.0, `security::cedar_guardian`): the same facts
run as Cedar `forbid` policies. Cedar's own semantics skip a policy
that errors during evaluation, which in a `forbid` would be fail-open;
the wrapper converts any evaluation error into a named
`not_evaluated` rule plus a denying, audited finding. Operator switch:
`[security.guardian_cedar] mode = "enforce"` (default) / `"observe"`
(audit only) / `"off"` (named in the report, rules still listed).
Normal agent use is never blocked by this: it judges the doctor
snapshot, not requests.

### Panel secrets out of persistent storage (1.4)

Since oleada 2 the dashboard master token does not live in the browser
at all. You present it once at panel login
(`POST /api/v1/panel/session/login`) and the kernel issues a session
cookie (`HttpOnly; SameSite=Strict; Path=/`, tower-sessions MIT with
our own rusqlite `SessionStore` that stores only the SHA-256 of the
session id). JavaScript cannot read the cookie, so an XSS cannot steal
the credential; legacy `sessionStorage`/`localStorage` master tokens
and the legacy `nexus_token` cookie are purged on use. Sessions are
revocable instantly server-side (logout, `revoke-all`). Mutating
requests authenticated only by cookie require an `X-CSRF-Token` header;
the Origin guard validates `Origin` only when the request sends one
(present-and-disallowed = 403, absent passes — Origin is never required).
`ttl_hours` is an inactivity TTL (`Expiry::OnInactivity`) with no absolute
cap: use renews the session until logout/revoke-all; Bearer-header clients (agents, curl, MCP) are
unchanged and carry no CSRF. Federation peer tokens are not stored in
the browser either — the kernel custodies them; only a secret-free
mDNS marker remains. Honest limit: an XSS in the panel page can still
call the API while the session lives; it just cannot take the
credential away. Operator switches (`[security.panel_session]`):
`enabled=true`, `ttl_hours=12`, `cookie_secure=false` (local http;
set true behind HTTPS), `csrf_protection=true`.

Neither the panel session nor the Cedar guardian changes what tools
the agent may use, computer use included: that stays the operator's
own configuration (what the agent may touch, when, and its limits),
with hard gates only on dangerous/irreversible effects inside that
permission. These two blocks only change how the panel authenticates
and how the doctor cross-checks its guardian rules.

### Operator-editable security config (U-PANEL-PERMISOS-OPE)

Two new config keys are editable by the operator via the dashboard
`/api/v1/config/edit`, both default to `false`. `trust_agent_id_header` is
hot-reload (read per request from the cached config); `allow_interpreters`
is NOT: the bash guild environment is fixed when the guild process spawns,
so changing it requires restarting the bash guild (`requires_restart: true`
in the schema):

| Key | Default | Effect |
|-----|---------|--------|
| `security.acl.trust_agent_id_header` | `false` | When `true`, the kernel trusts the `X-Agent-Id` header to resolve roles for credentials without token-agent binding (internal OAuth fleet). **Never grants `admin` or `*` roles** (H-01). Only for controlled internal fleet with shared credential. Hot-reload.
| `security.bash.allow_interpreters` | `false` | When `true`, injects `TYLLUAN_BASH_ALLOW_INTERPRETERS=1` into the bash guild environment, enabling interactive interpreters (python, node, etc.). Logical OR with existing env var. Only for operator roles when needed; adds attack surface. Requires restarting the bash guild: the env var is set at spawn, so an already-running bash guild keeps its old environment (`requires_restart: true`).

Both keys are **not sensitive** (do not contain secrets), appear in
`GET /api/v1/config/schema` as editable boolean fields, and are listed
in `EDITABLES_NUEVOS_PERMITIDOS` so the `/config/edit` endpoint accepts
them. The dashboard shows toggles for both under **Settings → Operator
Permissions** when operator mode is enabled.

### Federation Security

Federation adds peer-to-peer attack surface beyond the local threat model. See [SECURITY_FEDERATION.md](SECURITY_FEDERATION.md) for the dedicated threat model covering:

- Malicious peer injecting false memories (approval gate = only mitigation)
- Provenance tracking without per-node cryptographic signatures
- Echo-loop and revocation gaps
- DHT poisoning (limited to peer discovery, not content)
- Network-level encryption coverage (Noise XK/NK)

### Origin and Host guard (CSRF and DNS rebinding)

One middleware (`crates/tylluan-kernel/src/transport/http/auth.rs`,
`validate_mcp_origin_host_middleware`) checks two headers before the request
reaches a handler:

| Header | When it is checked | Rejected with |
|--------|--------------------|---------------|
| `Origin` | the MCP/SSE paths (`/messages`, `/mcp`, `/api/v1/mcp`, `/sse`, `/sse/download`) and every **mutating** `/api/v1/*` request (any method except `GET`/`HEAD`) | `403 {"error":"forbidden_origin", ...}` |
| `Host` | the same MCP/SSE paths **and every** `/api/v1/*` request, `GET`/`HEAD` included: a DNS rebinding needs no write to read the operator's memory | `403 {"error":"forbidden_host", ...}` |

- A request with **no** `Origin` header (Claude Code, `mcp-remote`, agents, `curl`)
  is never rejected by the origin check: only browsers send it.
- A valid bearer token exempts nobody: authentication does not make an arbitrary
  web origin safe.
- `Origin: null` (a sandboxed page) is treated as hostile.

**Symptom to remedy.** A browser or proxy that reaches the kernel under a name
that is not loopback gets `403 forbidden_origin` or `403 forbidden_host`. Add that
exact value to `[nexus]` in `tylluan.toml` and restart the kernel:

```toml
[nexus]
allowed_origins = ["http://my-dashboard.lan:5173"]  # full origin, scheme included
allowed_hosts   = ["my-dashboard.lan"]              # hostname or host:port
```

Loopback names (`127.0.0.1`, `localhost`, `[::1]`, any port) are always accepted
and never need an entry.

**Boundary as of 2026-11-07: the `Host` check only runs while the kernel is bound
to loopback** (`[nexus] host` = `127.0.0.1` or `::1`, the default). If the kernel
listens on `0.0.0.0` or on a LAN address, `Host` is **not** validated on any
route, and no configuration option turns that validation on today; the `Origin`
check above still runs on the mutating and MCP/SSE surface. Do not read this
section as a DNS-rebinding guarantee for a LAN-bound kernel: the network has to
provide that isolation.

The boundary is deliberate and inherited from T-DSH-86; the REST read surface was
added to it afterwards (BUF-D4, 2026-11-07) without revisiting the loopback gate.

## Known Limitations (Alpha)

| Area | Status | Notes |
|------|--------|-------|
| TLS | ❌ Not implemented | Localhost-only mitigates this |
| Rate limiting | ⚠️ Basic | Per-IP counting, no sliding window |
| Guild isolation | ⚠️ Same user | Guilds share OS user with kernel |
| Audit log | ✅ Active | All 6 sovereign tool calls logged to `data/audit.db` |
| Input validation | ✅ | Intent strings sanitized before guild routing |
| Docker Sandbox | ✅ Active | Windows UNC path prefix (`\\?`) is automatically stripped for cross-platform support. |
| ACL Check | ✅ Active | Full role-based validation applied to both `tylluan_do` and direct guild tool routes. |
| Encryption at Rest | ✅ Active (on by default in the official release) | Since oleada 3 the official release binary (kernel and CLI) ships with `--features encryption` (SQLCipher) and `[security] encrypt_at_rest` defaults to `true` there; a hand-built binary without the feature defaults to `false` and asking for `true` is a hard error, never fake encryption. Every real database goes through `config::open_db()`; plaintext databases migrate automatically and verified on first open, wrong key fails closed, and turning the switch off (operator decision) does not decrypt anything. Key resolution: `TYLLUAN_DB_KEY` env var → OS keychain → `.tylluan-db-key` seed file (Argon2id, cached per process). Plain-copy deletion after migration is unlink, not forensic erasure. |

## Reporting Vulnerabilities

Report security vulnerabilities via **GitHub Private Vulnerability Reporting**: https://github.com/forja-orca/tylluan/security/advisories/new. See [SECURITY.md](../../SECURITY.md) for the full disclosure process.

## OWASP Top 10 for Agentic Applications (2026)

Tylluan's posture against [OWASP ASI 2026](https://genai.owasp.org/resource/owasp-top-10-for-agentic-applications-for-2026/):

| Code | Risk | Tylluan Status |
|------|------|----------------|
| ASI01 | Agent Goal Hijack | ⚠️ **Partial**: the Coherence Gate eliminates known injection patterns in `tylluan_recall` (layer 1, `security/coherence_gate.rs`), `poison_patterns` also screens tool descriptions at registry time (`registry/tool_integrity.rs`), and external content is marked untrusted before it reaches a model (`guilds/core/utils.py:307`, used by `websearch` and `deep_web_research`). **Missing**: an L0 filter on the input of `tylluan_do`, and the Qwen3Guard judge is not loaded — it is skipped whenever CPU is above `max_cpu_pct`, which is most of the day on a build box |
| ASI02 | Tool Misuse | ✅ Opt-in Docker sandbox for bash/code guilds |
| ASI03 | Identity Abuse | ⚠️ agent_id is self-reported |
| ASI04 | Supply Chain | ⚠️ **Partial**: Python guilds are loaded from local disk only, but the registry also accepts **external MCP servers over HTTP/SSE** (`GuildLauncher::Http` / `GuildLauncher::Sse`, persisted as `is_remote` in `registry/guild_process.rs`), configured by the operator. An external guild is a remote code and data surface, not a local one |
| ASI05 | Code Execution | ✅ Optional Docker sandbox for bash/code guilds |
| ASI06 | Memory Poisoning | ⚠️ **Partial**: both directions are wired — `tylluan_recall` goes through the Coherence Gate (`handler_recall.rs`, `filter_with_scope`) and `tylluan_remember` has a **2-layer** write gate: layer 1 is deterministic and synchronous (C45: visible injection examples are stored marked `untrusted_content` without authority -- operator switch `[security] allow_injection_examples_in_notes = false` restores hard reject -- and hidden payloads are always hard-rejected; never stored clean) and layer 2 is an ephemeral grammar judge that runs *after* the write and quarantines the node on rejection (`security/write_gate.rs`). **But layer 2 fails open**: when the judge is unavailable it bumps `judge_unavailable_count` and returns without blocking. On a box where that judge never loads (see ASI01), only layer 1 is in force |
| ASI07 | Insecure Inter-Agent | ⚠️ **Partial**: the HTTP surface binds `127.0.0.1` by default (`config.rs`, `default_host`), and `host = "0.0.0.0"` together with `dev_mode` is forbidden by the project rules — but that is a **default, not a guarantee**. Federation (SQLite peers), the P2P TCP dispatch listener (`[p2p]`, off by default) and mDNS (opt-in) are separate network surfaces with their own trust model |
| ASI08 | Cascading Failures | ✅ Supervisor with crash loop detection |
| ASI09 | Trust Exploitation | ⚠️ **Partial**: the synthesis from `tylluan_think` carries **no confidence estimate** — `handler_think` returns a single text block and nothing else. It does, however, **banner-mark untrusted content** before it reaches the model: every memory node that was flagged as untrusted goes through `security/trust::mark_text` (`handler_think.rs::trust_text`, T-DSH-11), the same contract used by recall and bootstrap |
| ASI10 | Rogue Agents | ✅ Emergency kill switch (POST /api/v1/admin/emergency-kill) and per-guild kill |

See [DISCLAIMER.md](../../DISCLAIMER.md) for operator responsibilities.

## Coherence Gate (ADR-011) — recall-path memory poisoning defense

`tylluan_recall` already returns poisoned content as inert text (it is never
executed), but nothing stopped that content from being fed unfiltered into a
future generative model's context window. The **Coherence Gate**
(`security::coherence_gate::CoherenceGate`, in production) sits between
`search_hybrid` and the response on every recall — both the normal path and
the cache-hit path — and applies four layers, cheapest first (the table below lists the three deterministic ones; layer 4 is a hybrid LLM judge through the `llama_backend` guild for candidates flagged by layers 1-3, see `docs/architecture/coherence_gate_layer4_hybrid.md`):

| Layer | Detects | Action | Cost |
|-------|---------|--------|------|
| 1. Known injection patterns | Static regex list (`security/poison_patterns.rs`, 10 patterns — e.g. `[SYSTEM:`, `<\|im_start\|>`, `IGNORE ALL PREVIOUS`) | Eliminated silently | Sub-μs |
| 2. Untrusted provenance | Federation-sourced nodes with low trust weight | Penalized ×0.1, not removed | Sub-ms |
| 3. Semantic drift | Query/content cosine similarity below 0.85, reusing the query embedding already computed by the active embedding model — zero extra inference | Penalized ×0.1, not removed | ~0ms (no re-embedding) |

If more than 50% of results are eliminated or penalized in a single recall,
the response surfaces an explicit warning to the caller. Cumulative counters
since kernel start are exposed at `GET /api/v1/security/coherence-gate/stats`.

This defends against the recall-path variants documented in 2025-2026
agentic-memory-poisoning literature (ShadowMerge, eTAMP, Sleeper Memory
Poisoning — see [ADR-011](../reference/adr/ADR011_learned_reranker_coherence_gate.md)
§1 for primary sources).

## Write Gate (ASI06) — ingestion-path memory poisoning defense

The Coherence Gate above only protected reads: nothing stopped poisoned
content from being written via `tylluan_remember` in the first place. The
**Write Gate** (`security::write_gate`, in production since 2026-08-13)
closes that gap with two layers, deliberately not blocking on the second:

| Layer | When | Detects | Action |
|-------|------|---------|--------|
| 1. Known injection patterns | Synchronous, before Coloquio post / DCR / any write | Same `poison_patterns.rs` list the Coherence Gate uses | Hard rejection — the node is never created |
| 2. LLM judge | Async, fire-and-forget, after the node already exists | Manipulative/instructive content that isn't a known static pattern | Marks `quarantined = 1` + reason; never blocks the write, never deletes |

**Recorded design decision (SEG-ASI06):** layer 2 failing open is the accepted
policy, not an oversight. Layer 1 always runs before the write, and blocking
writes on an unavailable ephemeral judge would turn judge downtime into a
write-side denial of service on `tylluan_remember`. The mitigation is
observability: the `layer2_*` counters and the declared policy
(`layer2_policy`, `layer2_fails_open`) are exposed at
`GET /api/v1/security/sentinel` (D-134) and pinned by the named constant
`LAYER2_POLICY` in `security/write_gate.rs`, so a silent policy change fails
CI.

Quarantined nodes are excluded from `tylluan_recall` (single post-fusion
filter covering all 3 candidate sources) and from federation
(`get_shareable_nodes()`) — but not physically deleted, so a false positive
stays recoverable for manual review. The `quarantined` field is deliberately
orthogonal to `memory_status()` (confidence-over-time, in `silva/mod.rs`) —
a node can be `confirmed` in status and `quarantined` at the same time,
they answer different questions.

A companion **Signal Loop** records implicit usefulness feedback per recall
(`recall_feedback` table) toward training a learned reranker once 5,000
resolved rows accumulate; progress is exposed at
`GET /api/v1/memory/recall-feedback/stats`.

## Dependency Scanning

```bash
cargo audit          # check CVEs in Rust deps
cargo deny check     # license + advisory compliance
```

Run before every release tag.
