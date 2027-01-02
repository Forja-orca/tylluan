<p align="center">
  <img src="docs/assets/hero/2026-11-01_guardianes.jpg" alt="Illustration: a large blue owl with a glowing magical circle spreads its wings over a stone hall inscribed with runes while a party of small armoured characters, a golem, animals, a lobster and a robot stands ready" width="760">
</p>

<p align="center">
  <img src="assets/branding/logo.jpg" alt="Tylluan" width="140">
</p>

<h1 align="center">Tylluan</h1>

<p align="center">
  <strong>Local memory, a knowledge graph and guarded tool execution for AI agents.</strong><br>
  One kernel binary. Runs on your machine. Works with MCP clients.
</p>

<p align="center">
  <a href="https://github.com/forja-orca/tylluan/actions/workflows/ci.yml"><img src="https://github.com/forja-orca/tylluan/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green.svg" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/version-0.17.4-blue.svg" alt="v0.17.4">
  <img src="https://img.shields.io/badge/MCP-native-purple.svg" alt="MCP native">
</p>

<p align="center">
  <strong>English</strong> · <a href="README.es.md">Español</a>
</p>

---

Tylluan is a local server that your AI tools connect to over [MCP](https://modelcontextprotocol.io) or plain REST. It gives them three things they do not have on their own:

- **Memory that outlives the session.** Stored in a SQLite file on your disk. Keyword search works without any model, in any language; vector similarity and a knowledge graph need an embedding profile, and those models are English-language models (the `clinic` profile uses `bge-small-en-v1.5`; the default `mxbai-embed-large` is an English model). Search quality is being fixed, see [Where it stands](#where-it-stands-and-where-it-is-going).
- **Tools that actually run.** Shell, git, files, Docker, web search, databases and more, through [46 "guilds"](guilds/README.md) (separate tool programs). `tylluan_do` has a plan (dry-run) mode, and calls made through the MCP tools are audited.
- **One shared place for several agents.** Clients you connect with the operator token share the same memory and can talk in shared channels.

You bring the model and the client (Claude Code, Cursor, VS Code, …). Tylluan brings no language model of its own; its embedding models (optional) run locally. It is not a chat app and not an agent framework.

> **Research software.** Tylluan runs real commands on your machine and has had no independent third-party security audit. Read [Security](#security-what-it-protects-and-what-it-does-not) and [DISCLAIMER.md](DISCLAIMER.md) before you put anything sensitive near it.


## Where it stands and where it is going

Tylluan is being narrowed to what it can do well: **basic tools, a protected memory, a defense shell, a disposable computer for the agent, and an encrypted link between Tylluan instances.** In the diagrams, colour means it exists on the `main` branch; faded and dashed means it is the goal and **is not built yet**. The latest release, v0.17.4, is older than `main`.

<p align="center">
  <img src="docs/assets/how-it-fits.svg" alt="How Tylluan fits together. Exists today: MCP and REST clients and the web dashboard reach access control (bearer token, roles, audit) and the defense shell; tylluan-cli join enrolls agents; tylluan_do routes plain-language requests to 46 guilds, memory and Coloquio channels. Not built yet: code mode, a disposable microVM computer, an encrypted iroh link and a guest channel that is never stored in memory." width="100%">
</p>

**Known problems today**

- **Search changed; the change alone did not raise the score.** The keyword search used to require every word of the query to match (8 of 40 on our private bank of questions about real notes). It now matches any word and ranks with BM25, ignoring Spanish/English stopwords; outside the kernel that answered 25 of 40. Inside the kernel, measured on 2026-12-28, the same bank scored 25 of 40 with the old behavior and 25 of 40 with the new one, vectors off: the change alone did not improve it. The bank is not yet run by CI and the score will be measured with vectors on, so the goal below stays open.
- **Maintenance now archives instead of deleting (on `main`, not in a release yet).** Older `main` builds removed 2,174 memory nodes from a copy of a real database in one start. With the fix, a copy of 21,742 nodes lost none in 81 minutes and two maintenance cycles. Back up the `data/` folder before you upgrade.
- **A newly approved agent can do little.** [`tylluan-cli join`](docs/guides/JOIN.md) connects it without copying tokens, but by default it enters as `reader`: it cannot save memories or use most guilds until you give it a wider role.
- One guild (`repo_import`) did not answer in our last check; the other 45 did.

**Being built, in this order**

| Goal | Done when |
|---|---|
| Better search, without downloading models | 25 of 40 or better inside the kernel, checked by CI |
| A smaller product and a clean first install | a new installation starts with an empty memory |
| Code mode: the agent writes one program over all tools | 500 tools do not make the model's context grow |
| A disposable computer (microVM) to run things safely | a destructive script runs inside it and your machine is untouched |
| Agents you approve can use everything | an approved agent saves memories and uses guilds without editing configuration |
| Guests from another Tylluan over an encrypted link | the guest talks in its channel and sees nothing else |

The disposable computer was tried with [microsandbox](https://github.com/superradcompany/microsandbox) on a clean Windows 11 inside a virtual machine: isolation held; creating a machine took 14 to 30 s and a command in a running one about 1 s. It is not part of Tylluan yet.

## Install

| Platform | Release binary |
|----------|----------------|
| Linux x86_64 | `tylluan-x86_64-unknown-linux-gnu.tar.gz` |
| Windows x86_64 | `tylluan-x86_64-pc-windows-msvc.tar.gz` |

These are the only two platforms Tylluan tests and supports: **Windows x86_64 and Linux x86_64 (WSL included)**. Releases published up to 0.17.x also shipped macOS (Apple Silicon) and Linux ARM64 binaries: they remain available on the [releases page](https://github.com/forja-orca/tylluan/releases), but they are no longer tested or supported.

```bash
# Linux (WSL included) — pinned to the v0.17.4 release, not the moving main
# branch. Download, inspect, then run: piping a script straight into a
# shell means executing whatever the network served (C-09).
curl -fsSLO https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.sh
less install.sh
bash install.sh

# Windows (PowerShell): same idea — download, inspect, run.
Invoke-WebRequest https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.ps1 -OutFile install.ps1
notepad install.ps1
.\install.ps1
```

The installer downloads that release's tarball, verifies its SHA-256 against the
release's external `checksums.txt` manifest **before** extracting anything, and
refuses archive members outside a whitelist. If you would rather check by hand
first: download the tarball and `checksums.txt` from the
[releases page](https://github.com/forja-orca/tylluan/releases), run
`sha256sum -c checksums.txt`, or verify the build provenance with
`gh attestation verify <tarball> -R Forja-orca/tylluan`.

### Windows, in plain words

If you have never used a terminal, this is the whole of it. Open **PowerShell** (Start menu, type
`PowerShell`), paste the line above and press Enter. It downloads Tylluan into your user folder
(`~/.tylluan/bin`).

- If your computer is missing **Python 3.11**, the installer asks first, then installs it
  inside your user folder; your own Python is never touched. The one exception to
  "nothing system-wide" is the **Visual C++ runtime**: if it is missing, the installer
  asks for your consent and installs it for the whole system (Windows may ask for
  administrator permission), because the Tylluan binaries cannot start without it.
  Saying no is fine: the installer prints the exact command to do it yourself.
- It takes about **6 minutes**, and the **first start** needs **up to 5 minutes** more while it
  prepares local models. The window can look stuck; that is normal.
- When it works you will see `Tylluan is running at http://127.0.0.1:47004`. Later,
  `curl http://127.0.0.1:47004/health` answers `"status":"ok"` while it is running.
- **If something fails**, the window stays open: the last `FAIL` line says what is missing and the
  exact command that fixes it. Copy that line when you ask for help. If it stopped before printing
  that line, run the same command again: repeating it is safe.

This puts `tylluan-nexus` (the kernel) and `tylluan-cli` in `~/.tylluan/bin/` and adds them to your `PATH`. Open a new terminal afterwards.

The kernel needs no Rust, Python or Node. The 46 guilds behind `tylluan_do` are Python programs and need **Python 3.11 or newer (CI tests 3.12) and FastMCP**. The installers create `~/.tylluan/.venv` and install those dependencies there from the hash-locked `guilds/requirements-hashes.txt` (one time, needs network, never touches your system Python); the kernel prefers that interpreter on its own. `--skip-guild-deps` / `-SkipGuildDeps` skips the step, and if a release ever ships without the hashes file the installer refuses to pip-install anything. Without the dependencies those guilds fail to start and `/api/v1/doctor` reports `degraded`. Memory and recall work without Python.

To build from source, see [docs/getting-started/QUICKSTART.md](docs/getting-started/QUICKSTART.md).

## Start and connect

The installer already did both steps: it wrote the configuration
(`tylluan-cli install --profile portable`) and left the kernel running. Check:

```bash
curl -s http://127.0.0.1:47004/health
```

Expect `"status":"ok"`. The dashboard is served by the same kernel: open
<http://127.0.0.1:47004/> in your browser (the published binaries embed it since
v0.17.4; see below). To start it yourself later — always in this order, install
first, then start:

```bash
tylluan-cli install --profile portable   # first time only: writes the configuration
tylluan-cli start
```

Starting without a configuration makes the first start load the default embedding
model, and that cold preload took about 52 s in our test (a Xeon E5-2680 v4 with
no configuration file); the CLI waits 180 s for the kernel to answer, so it does
come up — installing first just skips that wait. The kernel listens on
`127.0.0.1:47004`. Authentication is on by default: on first start it creates a
bearer token at `~/.tylluan/.tylluan-token` (the directory the installer starts
the kernel from; if you start it yourself elsewhere, the token is
`.tylluan-token` in that directory). Keep that file private; whoever holds the
token can run tools on your machine.

Connect a client over Streamable HTTP at `/mcp`, sending the token in an
`Authorization` header. For Claude Code:

```bash
claude mcp add --transport http tylluan http://127.0.0.1:47004/mcp \
  --header "Authorization: Bearer $(cat ~/.tylluan/.tylluan-token)"
```

On Windows PowerShell:

```powershell
claude mcp add --transport http tylluan http://127.0.0.1:47004/mcp --header "Authorization: Bearer $(Get-Content $env:USERPROFILE\.tylluan\.tylluan-token)"
```

Other clients take the same URL and header. For Cursor, VS Code, Claude Desktop
and others see [integrations/](integrations/) for sample configs (they read the
token from the `TYLLUAN_TOKEN` environment variable) and
[docs/guides/DEV_MODE_OFF_GUIDE.md](docs/guides/DEV_MODE_OFF_GUIDE.md) for where
each client takes the token. Use `127.0.0.1`, not `localhost`: on Windows
`localhost` can resolve to IPv6 first and miss the kernel.

## Try it

```bash
TOKEN=$(cat ~/.tylluan/.tylluan-token)

# Store a memory
curl -X POST http://127.0.0.1:47004/api/v1/memory/write \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"content": "Tylluan keeps my notes in a local SQLite file."}'

# Retrieve it (the default `portable` profile matches keywords only, ranked by BM25)
curl "http://127.0.0.1:47004/api/v1/memory/search?q=notes" \
  -H "Authorization: Bearer $TOKEN"
```

From an MCP client you do not call these endpoints. You just ask your agent to remember or recall something, or to run a task ("show me the last 10 commits in this repo"), and it uses the tools below.

## The five tools

With the default configuration of the current `main` branch, every connected client sees exactly these five tools, however many guilds run underneath.

| Tool | What it does |
|------|--------------|
| `tylluan_do` | Runs a task described in natural language by routing it to a guild |
| `tylluan_remember` | Stores knowledge |
| `tylluan_recall` | Searches long-term memory (keyword; vector and graph with an embedding profile) |
| `tylluan_think` | Reasons over the knowledge graph |
| `tylluan_graph` | Direct graph operations: triples, paths, PageRank |

<p align="center">
  <img src="docs/assets/memory-flow.svg" alt="Memory. Exists today: tylluan_remember passes an injection filter and is stored in SilvaDB; tylluan_recall runs a ranked any-word keyword search (BM25, no model needed), optionally vectors and graph, a coherence gate filters the results, and nothing is deleted on its own: maintenance archives instead of deleting." width="100%">
</p>

## Profiles

One kernel binary, three configurations that trade retrieval quality for footprint.

| Profile | Embeddings | Extra model download | Measured |
|---------|-----------|----------|----------|
| `portable` (default install profile) | none, BM25 keyword search only | 0 MB | Windows start time and memory, below |
| `clinic` | BGE-Small, 384 dimensions | about 134 MB (file size of the `model.onnx` that is loaded, measured 2026-11-29) | not measured |
| `server` | mxbai-embed-large, 1024 dimensions | 1.34 GB (`onnx/model.onnx` = 1,336,854,282 B in `mixedbread-ai/mxbai-embed-large-v1`) | not measured |

`portable` was measured on 2026-10-26 with the published v0.17.1 Windows x86_64 release (a 15.4 MB download), four cold starts with an empty database: healthy after 12.8 to 16.8 s, 38.7 to 40 MB resident, and no outbound network connection or non-local UDP socket in the 10 seconds after it became healthy. That machine was not idle (a production kernel and development tools were running), so read the start time as an upper bound. The script is [scripts/measure_portable_start.ps1](scripts/measure_portable_start.ps1); the machine and the raw runs are in [portable_start_2026-10-26.json](docs/reference/measurements/portable_start_2026-10-26.json). Linux (including WSL) has **not** been measured with this script: the numbers above are Windows x86_64 only.

To change profile, stop the kernel first, then run `tylluan-cli install --profile server --force`. It overwrites `tylluan.toml` and starts a kernel on the default port, so do not leave another kernel running. `tylluan-cli start --setup` can pick a profile from your RAM and GPU.

## Why Tylluan, and why not

**Why**

- Your memory is a SQLite file you can open with any SQLite tool. No account, no API key, no service to keep alive.
- One compiled kernel binary, MCP-native, shared by every client you connect.
- Local by default: embeddings run in-process with ONNX Runtime, and routing a task to a guild uses local embeddings (keyword scoring in the `portable` profile), not a cloud model.

**Why not**

- Mem0, Letta, Zep, Cognee and others have years of production use and larger communities. Tylluan is young; v0.17.4 is its latest release.
- It is not a hosted service. There is no team dashboard, no managed backup and no support. The local React dashboard **is** embedded in the published binaries since v0.17.4: after installing, open <http://127.0.0.1:47004/>. If you build from source instead, add `--features bundled-dashboard` or the kernel serves no panel.
- It is not hardened for hostile networks. Keep it on `127.0.0.1`.
- Several guilds need Python 3.11 or newer, and some (web search, for example) reach the internet when you ask them to.

**Retrieval quality.** On a public benchmark, LongMemEval-S (50 questions), with an embedding model, `main` scored Recall@5 84% with the default `mxbai-embed-large` ([raw](benchmarks/longmemeval_2026-11-07_mxbai.json)) and 82% with BGE-M3 ([raw](benchmarks/longmemeval_2026-11-07_bgem3.json)), measured on 2026-11-07. It is a small set and it says little about everyday use: on our own notes the result is much worse (see [Known problems](#where-it-stands-and-where-it-is-going)).

## Security: what it protects and what it does not

- **Network.** By default the kernel binds to `127.0.0.1` only. Never combine `host = "0.0.0.0"` with `dev_mode = true`, which would be an unauthenticated remote shell on your network; if you do, the kernel logs a critical warning and forces the host back to `127.0.0.1`.
- **Authentication.** On by default (`dev_mode = false`). Every API and MCP call needs the bearer token, except a short public list: the health check, discovery, the dashboard's static files, and four endpoints under `/api/` (federation ping, federation sync send and receive, and the MCP probe). The exact list is `is_public_bypass_path` in `crates/tylluan-kernel/src/transport/http/auth.rs`.
- **Requests from web pages.** A page open in your browser could otherwise talk to the kernel on `127.0.0.1`. From v0.17.2 on the five MCP and SSE routes (`/messages`, `/mcp`, `/api/v1/mcp`, `/sse`, `/sse/download`) and every non-GET, non-HEAD route under `/api/v1/` reject requests with a non-local `Origin` or `Host` with 403, and the MCP endpoint requires `Content-Type: application/json`. If you run v0.17.1, keep `dev_mode = false`: a web page does not have your token, so it cannot call an authenticated kernel.
- **Memory poisoning.** A coherence gate filters what `tylluan_recall` returns, with deterministic pattern, provenance and drift checks. An optional model-based classifier for ambiguous cases is off by default; when you enable it, it can quarantine or down-weight a memory. The plain REST search endpoint is not behind this gate yet.
- **Tools.** Guilds run as normal operating-system processes with your user's rights. An opt-in Docker sandbox (`[security.sandbox]` in `tylluan.toml`, needs Docker) can isolate the bash and code guilds, or every guild in its `strict` profile. It is off by default, so out of the box a guild can do anything you can do. Tool calls made through the MCP tools are written to a hash-chained audit log; the direct REST endpoint for calling a guild is not audited yet, and an audit write that fails is logged as a warning rather than stopping the call.
- **Not covered.** No independent third-party security audit. Syncing between instances is meant for a local network or your own VPN, not the open internet.

How to report a vulnerability: [SECURITY.md](SECURITY.md). Threat model: [docs/concepts/SECURITY.md](docs/concepts/SECURITY.md).

## Connecting two Tylluans

**Today:** the code on `main` can sync memories between instances on a local network or a private VPN, with peers approved one by one ([docs](docs/concepts/FEDERATION.md)). It has not been tested over the open internet, and **it is going to be removed**.

**Goal:** instead of syncing memories, an agent will be able to visit another Tylluan as a guest and talk in one shared channel, over an encrypted link built with [iroh](https://github.com/n0-computer/iroh), with no open ports. Guest messages will never enter the memory. Not built yet.

## Stop, your data, uninstall

- **Stop:** `tylluan-cli stop`. With authentication on it needs the token: pass `--token`. If more than one kernel runs, also pass `--port` (or `--data-dir`) so it stops the right one.
- **Your data:** the SQLite database is `./data/tylluan.db` relative to the directory the kernel was started from, with the rest of its files in `data/` there. Back it up by copying that folder while the kernel is stopped.
- **Uninstall:** stop the kernel first (`tylluan-cli stop`) and back up your data. Run `bash scripts/uninstall.sh` (Linux/macOS) or `powershell -File scripts/uninstall.ps1` (Windows): it removes the launchers in `~/.tylluan/bin` and **keeps your memories**, the graph and the token. Only `--purge` (or `-Purge`) deletes data, and it asks you to type `BORRAR` after making a timestamped copy. Then remove the `PATH` entry the installer added. If you lose the token, delete `.tylluan-token` and restart: a new one is generated, and every client must be given it again.

## Status

2611 tests across Rust kernel (lib), `tylluan-link` and `tylluan-fsrs` pass; CI runs them on every push together with clippy, `cargo-deny`, Python lint and the security audit suite.

- **Latest release:** v0.17.4 (2026-11-23). Work since then lives on `main`; see [CHANGELOG.md](CHANGELOG.md).
- **What is planned and what is not:** [ROADMAP.md](ROADMAP.md). Current state of every claim: [STATUS.md](STATUS.md).
- **Platforms:** Windows x86_64 and Linux x86_64 (WSL included) — the only two we test and support. CI runs the tests on Linux x86_64, and the release workflow builds only those two targets (macOS and Linux ARM64 were dropped, D221). The start-up measurement above was taken on Windows x86_64.

## Documentation

| | |
|---|---|
| [Quickstart](docs/getting-started/QUICKSTART.md) | Configuration, authentication, troubleshooting, building from source |
| [Architecture](docs/concepts/ARCHITECTURE.md) | How the pieces fit |
| [Guilds](guilds/README.md) | The 46 tool programs behind `tylluan_do` |
| [Architecture decisions](docs/reference/adr/) | Why things are the way they are |
| [Contributing](CONTRIBUTING.md) | How to help |
| [Discussions](https://github.com/forja-orca/tylluan/discussions) | Support and community questions |

## License

[MIT](LICENSE).
