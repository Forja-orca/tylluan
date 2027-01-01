# Tylluan Quickstart Guide

This guide gets you up and running with **Tylluan**, the sovereign local-first memory and multi-agent coordination kernel.

---

## 1. Prerequisites

- **Rust:** 1.99.1 (pinned in `rust-toolchain.toml`) if building from source.
- **Git:** for repository operations.
- **Python:** 3.12+ (optional; required only if running Python guilds).
- **Node.js & pnpm:** (optional; required only if running the React dashboard in `dashboard/`).

---

## 2. Quick Installation

### Option A: Automated Binary Installer (Recommended)

Run the automated installer for your platform:

```bash
# Linux (WSL included)
curl -fsSL https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.sh | bash

# Windows (PowerShell)
irm https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.ps1 | iex
```

The installer downloads the pre-built release binaries (`tylluan-nexus` and `tylluan-cli`) into `~/.tylluan/bin/`, adds them to your PATH, creates `~/.tylluan/.venv` and installs the Python guild dependencies there from the hash-locked `guilds/requirements-hashes.txt` (one time, needs network, never into your system Python), writes a `tylluan.toml` with the `portable` profile and starts the kernel. Open a new terminal afterwards so the PATH change takes effect. `--no-start` writes the config without starting the kernel, and `--skip-guild-deps` / `-SkipGuildDeps` skips the Python dependencies. The commands above are pinned to the v0.17.4 release (not the moving `main` branch); the installer verifies the tarball's SHA-256 against the release's external `checksums.txt` manifest before extracting, and the published binary embeds the dashboard at <http://127.0.0.1:47004/> (source builds need `--features bundled-dashboard`).

**Supported platforms.** Tylluan tests and supports Windows x86_64 and Linux x86_64 (WSL included): those are the only platforms current releases ship binaries for. Releases up to 0.17.x also shipped macOS (Apple Silicon) and Linux ARM64 binaries; they remain on the [releases page](https://github.com/forja-orca/tylluan/releases) but are no longer tested or supported, and the installers reject them with the reason instead of failing as if the network were down (`install.sh:49-63`). On those platforms, build from source (Option B).

### Option B: Build from Source

```bash
git clone https://github.com/Forja-orca/tylluan.git
cd tylluan

# Build kernel + CLI binaries (same as the official release: SQLCipher
# encryption at rest on by default; on Windows this needs nasm installed)
cargo build --release -p tylluan-kernel --features encryption
cargo build --release -p tylluan-cli --features encryption

# (Optional) Embed the web dashboard so the kernel serves it at /, like the
# installed release does: build the dashboard first, then rebuild the kernel
# with the feature (same order as the release pipeline, release.yml)
cd dashboard
pnpm install --frozen-lockfile && pnpm run build
cd ..
cargo build --release -p tylluan-kernel --features encryption,bundled-dashboard

# (Optional) Set up Python virtual environment for guilds
python -m venv .venv
source .venv/bin/activate    # On Windows: .venv\Scripts\activate
pip install --require-hashes -r guilds/requirements-hashes.txt
```

The compiled binary will be located at `target/release/tylluan-nexus` (or `target/release/tylluan-nexus.exe` on Windows).

Without `bundled-dashboard` the kernel answers `Dashboard not built. Run: cd dashboard && pnpm build` at <http://127.0.0.1:47004/> (`crates/tylluan-kernel/src/transport/http/mod.rs:2193`).

---

## 3. Starting the Kernel

Launch via the CLI tool or run the binary directly:

```bash
# Via tylluan-cli (locates the binary automatically)
cargo run -p tylluan-cli -- start

# Or directly via compiled binary
./target/release/tylluan-nexus
```

### Process Isolation Rule
**Never start a second kernel from the same working directory as an active running kernel.**
If the configured port (`47004` by default) is occupied, the kernel retries that port for the configured window and then **fails with a clear error**; it does not silently choose another port. For multiple instances or isolated testing environments, assign an independent directory, distinct config (`tylluan.toml`), explicit `TYLLUAN_DATA_DIR`, and dedicated `--port`.

---

## 4. Installation Profiles

Select a profile tailored to your hardware and deployment target:

| Profile | Semantic Embeddings | Memory Footprint | Recommended Use Case |
|---|---|---|---|
| **`portable`** | None (BM25 lexical search only) | ~34 MB resident idle | Zero-dependency, lightweight containers |
| **`clinic`** | BGE-Small (384-dim, 134 MB) | Low RAM footprint | Edge devices, offline clinic workstations (~200k docs on 8 GB RAM) |
| **`server`** | `mxbai-embed-large` (1024-dim) | Standard production | Full hybrid semantic search (BM25 + vector RRF + Silva graph) |

Initialize a specific profile using `tylluan-cli`:

```bash
tylluan-cli install --profile portable
# or:
tylluan-cli install --profile server
```

---

## 5. Connecting via MCP (Model Context Protocol)

Tylluan speaks MCP over Streamable HTTP at `/mcp`. Use that: the older SSE transport is deprecated in the MCP
specification.

### Authentication
With `dev_mode = false` (the default), the kernel generates a random bearer token on first boot if none is set and writes it to `.tylluan-token` in the **current working directory of the kernel process** (the directory you started it from). The installer starts it in `~/.tylluan`, so the file is `~/.tylluan/.tylluan-token`. Keep that file private.

### Claude Code

```bash
claude mcp add --transport http tylluan http://127.0.0.1:47004/mcp --header "Authorization: Bearer $(cat ~/.tylluan/.tylluan-token)"
claude mcp list
```

On Windows (PowerShell):

```powershell
claude mcp add --transport http tylluan http://127.0.0.1:47004/mcp --header "Authorization: Bearer $(Get-Content $env:USERPROFILE\.tylluan\.tylluan-token)"
claude mcp list
```

### Other MCP clients

Add a **Streamable HTTP** server with URL `http://127.0.0.1:47004/mcp` and the header
`Authorization: Bearer <your token>`. Each client writes this in its own way: check its documentation. Only Claude
Code has been tested end to end with these instructions.

---

## 6. Sovereign Tools (CONTRACT-01)

The kernel exposes exactly 5 sovereign tools:

1. **`tylluan_remember`**: Store episodic or semantic facts in the Silva memory graph with automatic decay (duplicate merging runs later in the DreamCycle consolidation, not on the write path).
2. **`tylluan_recall`**: Hybrid retrieval combining BM25, vector embeddings, and Personalized PageRank graph exploration.
3. **`tylluan_think`**: Structured internal reasoning and multi-hop hypothesis testing.
4. **`tylluan_graph`**: Direct topology queries, neighbor traversal, and semantic relationship discovery.
5. **`tylluan_do`**: Dispatch tasks to routable Python guilds (vision, scraping, system diagnostics, audio).

---

## 7. Python Guilds

Guilds extend Tylluan's execution capabilities. Guild scripts in `guilds/` are auto-discovered on boot (46 default routable guilds).

The installers already do this: they create `~/.tylluan/.venv` and install the dependencies from `guilds/requirements-hashes.txt` there (never into your system Python). For a source build, use the repository's own virtualenv with the same hash-locked file:

```bash
# Source builds only — a release install already has ~/.tylluan/.venv
python -m venv .venv
source .venv/bin/activate        # Windows: .venv\Scripts\activate
pip install --require-hashes -r guilds/requirements-hashes.txt

# Verify guild status
tylluan-cli doctor
```

If a release ever ships without `requirements-hashes.txt`, the installer refuses to pip-install anything: there would be no hashes to verify. `--allow-unhashed-deps` / `-AllowUnhashedDeps` overrides that on purpose, and says so in red.

---

## 8. Essential Verification Commands

```bash
# Health check (returns JSON with status, version, and active commit)
curl http://127.0.0.1:47004/health

# Silva memory graph statistics
curl -H "Authorization: Bearer $(cat ~/.tylluan/.tylluan-token)" http://127.0.0.1:47004/api/v1/silva/stats

# Diagnostics and self-audit
tylluan-cli doctor
tylluan-cli audit
```

---

## 9. Security Principles

- **Localhost Default:** The kernel binds to `127.0.0.1` by default. Never bind `0.0.0.0` with `dev_mode = true` enabled.
- **Fail-Closed Permissions:** with `dev_mode = false` (the default) every mutating operation requires explicit bearer token authentication; `dev_mode = true` is for local development only.
- **Untracked Tokens:** `.tylluan-token` is strictly git-ignored; never commit secret keys to version control.

---

## 10. Next Steps

- Overview and the binary Quick Start (4 steps): [README](../../README.md).
- Security model and reporting: [SECURITY](../../SECURITY.md) and [concepts/SECURITY](../concepts/SECURITY.md).
