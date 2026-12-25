#!/usr/bin/env bash
# Verifies that every file path and port number cited in the docs actually
# matches reality, and that AGENTS.md/CLAUDE.md don't contradict each other
# on the current version.
#
# Why this exists: real doc-drift incidents in the 2026-09-11 cycle -- the
# README's architecture Mermaid diagram broke on GitHub, README/STATUS
# claimed "49 guilds" when the real catalog had 46, the OpenClaw/Hermes
# template cited port 3030 while the real kernel port was 4000, now 47004 (fixed in
# d72f93d), and AGENTS.md:62 cited "v0.17.0 (tagged 2026-08-23)" while
# CLAUDE.md:90 cited "v0.16.0+ (unreleased)" -- the universal agent file and
# the Claude Code file contradicting each other on the current milestone.
# Nothing forced docs to stay honest about the paths, ports and versions they
# cite -- the same gap check_head_sync.sh (HEAD) and check_test_count.sh
# (tests) already close for their two dimensions. This is that same pattern.
#
# Five checks:
#   1. Every backtick-cited path in STATUS.md, README.md, AGENTS.md,
#      CLAUDE.md and docs/**/*.md that looks like a repo path (contains '/'
#      or a known source extension) must exist on disk.
#   2. Every port cited as :NNNN in those docs must equal the real kernel
#      port from tylluan.toml [nexus] (line ~201: port = 47004). EXCEPTION:
#      lines that are clearly historical context ("antes", "histórico",
#      "migró", "previously", "commit <hash> migro") are not errors -- the
#      port was different at an earlier point. If we can't tell confidently,
#      we skip it rather than risk a hard false positive.
#   3. The "## Estado actual" version in AGENTS.md must match the one in
#      CLAUDE.md (different audiences, same current milestone).
#   4. STATUS.md's canonical HEAD/test-count line must sum correctly
#      (MD-6 arithmetic-drift class).
#   5. AGENTS.md's test-count line must sum correctly AND match
#      STATUS.md's canonical total (2026-10-10, José: extend the gates to
#      AGENTS.md -- it had drifted to "790 en verde" while reality was
#      1079, and only README had a real-count gate). Real-count validation
#      lives in check_test_count.sh; this check is the grep-only layer that
#      also runs in jobs that don't execute cargo.
#
# Usage: scripts/check_docs_reality.sh
# Exit 0 if no findings, exit 1 if any. This script only REPORTS -- it never
# edits docs. A human or agent reviews the output and fixes the docs.
#
# Wired into scripts/verify.sh and CI (2026-09-27) -- ran clean against the
# real repo before cabling, per the note above.

set -euo pipefail
cd "$(dirname "$0")/.."

DOCS=(STATUS.md README.md AGENTS.md CLAUDE.md)
# Tracked docs ONLY (T2590 punto 1, TL 2026-11-03): `find docs` also scanned
# gitignored local notes (docs/internal/*), which exist per-checkout and never
# reach CI — the gate then produced per-agent results that can't be compared
# (and cost 452 s of scanning private files). The reference-path side of this
# script already used `git ls-files`; aligning the scanned set to tracked
# files makes local and CI coverage identical.
while IFS= read -r d; do
    DOCS+=("$d")
done < <(git ls-files -- 'docs' | grep '\.md$' | sort)
# Test hook: DOCS_REALITY_DOCS="a.md b.md" replaces the doc list (used to
# prove the checks are not vacuous against a fixture; never set in CI).
if [ -n "${DOCS_REALITY_DOCS:-}" ]; then
    read -r -a DOCS <<< "$DOCS_REALITY_DOCS"
fi

# The kernel's real port lives in the [nexus] section (line ~201: port = 47004).
# `tylluan.toml` is the LIVE config (gitignored -- absent in a clean clone/CI,
# it also has OTHER services' ports, llama 9000 etc.); `tylluan.example.toml`
# is the versioned source of truth the docs actually describe. Prefer the
# live file when it exists locally (catches a real drifted port a developer
# is running), fall back to the example (always present, what CI has), and
# fail loudly instead of dying in awk if somehow neither exists (2026-09-27
# incident: this exact awk call on a missing `tylluan.toml` killed the whole
# script silently -- exit 2, zero of its 3 checks run -- found by external
# audit, fifth round).
port_source="tylluan.toml"
[ -f "$port_source" ] || port_source="tylluan.example.toml"
if [ ! -f "$port_source" ]; then
    echo "❌ check_docs_reality.sh: neither tylluan.toml nor tylluan.example.toml found -- cannot determine the real kernel port. Run from the repo root."
    exit 1
fi
real_port=$(awk '/^\[nexus\]/{f=1} f&&/^port[[:space:]]*=/{ if (match($0, /port[[:space:]]*=[[:space:]]*[0-9]+/)) { v=substr($0, RSTART, RLENGTH); gsub(/[^0-9]/,"",v); print v; exit } }' "$port_source" | head -1)
echo "Real port ($port_source [nexus]): ${real_port:-<none>}"
echo "Docs scanned: ${#DOCS[@]} (STATUS.md, README.md, AGENTS.md, CLAUDE.md, tracked docs/**/*.md only)"
echo ""

problems=0
low_conf=0

# Lines that mark a port mention as NOT a claim about "the" kernel port --
# either historical context, or a deliberate second/other instance (Docker
# secondary, restore drill, a second federation peer). Found by running this
# script for real before wiring it (2026-09-27, fifth external audit round):
# without this, FEDERATION.md/FEDERATION_TWO_INSTANCES.md/ARCHITECTURE_BLUEPRINTS.md
# (documented Docker-secondary instance on :3040), RUNBOOK_RESTORE.md (ephemeral
# restore-drill instance on :3045) and spike_inference_mesh_2node_plan.md (a
# second federation peer, "node-b") would all be permanent false positives --
# exactly the class of noise the script's own original header warned about
# ("must first run clean ... without false positives").
hist_regex='antes|historico|hist[oó]rico|migro|migr[oó]|previously|was port|old port|former port|commit [0-9a-f]{7,}|secondary|secundari|docker.compose|node-b|node b|drill|ef[ií]mera|restaur|aislad[oa]|isolated|test kernel|kernel de test'

# ── Check 1: backtick-cited paths must exist ──────────────────────────────
# History: until 2026-10-16 this loop used `grep -nEo '\`[^\`]+\`'`; in GNU
# grep `\`` is the start-of-buffer anchor, so the check matched NOTHING and
# passed vacuously for its whole life. A plain backtick regex then produced
# ~1300 false positives (leftover backticks, `file.rs:110`, crate-relative
# paths, API routes). This version does ONE awk pass over every doc (no
# per-match process spawning) against `git ls-files` loaded once:
#   - inline code spans are the text between paired backticks; fenced code
#     blocks (``` / ~~~) are skipped -- they hold commands, not citations;
#   - the first whitespace-delimited token is taken, `./`/`../` and a
#     `:line`/`:line-line`/`#Lnn`/`:symbol` suffix and trailing punctuation
#     are dropped;
#   - URLs (`://`), anything starting with `/` (API routes, absolute paths),
#     globs, placeholders (`<`, `{`, `$`), ellipsis, flags, `~`, `@`, `=`,
#     `\`, `::` and other non-path inline code are ignored;
#   - a token is judged only if it ends in a known source extension, or
#     contains '/' AND its first component is a real tracked directory name
#     (so `origin/main`, `BAAI/bge-m3`, `application/json` are not paths);
#   - it EXISTS if it equals a tracked file/directory or is a path suffix of
#     one (`router/catalog.rs` -> crates/tylluan-kernel/src/router/catalog.rs,
#     which covers crate src roots, guilds/, docs/, dashboard/, scripts/);
#   - lines matching hist_regex (above) or describing removed/renamed files
#     are historical context, not current claims, and are skipped.
# Runtime/gitignored artifacts that docs legitimately cite but that are never
# tracked (so absent from `git ls-files` and from a clean CI clone):
#   dirs  data/ target/ node_modules/ .venv/ venv/ -- runtime DBs, cargo
#         build output, JS/Python deps (all in .gitignore);
#   files .tylluan-token (bearer token, gitignored by design), tylluan.toml
#         (live config, gitignored; tylluan.example.toml is the tracked one),
#         .env (local secrets);
#   ext   *.db *.sqlite *.db-wal *.db-shm -- SQLite stores created at runtime;
#   registry.json (persisted guild registry, gitignored), backup-manifest.json
#   (written by `tylluan-cli backup` into the backup dir, never in the repo).
# Files that live OUTSIDE the repo by definition (MCP client configs the docs
# tell users to edit): claude_desktop_config.json, mcp.json, .vscode/mcp.json,
# mcp_settings.json, cline_mcp_settings.json. Not path claims about this repo.
# Agent auto-memory notes (incident_*/feedback_*/project_*/session_*/role_*.md)
# live in the operator's memory dir, not the repo -- skipped by name pattern.
# Inline code that is a protocol method, not a path: MCP JSON-RPC methods
# (tools/list, tools/call, resources/list, resources/read, prompts/list, ...).
# Rust module equivalence: `foo.rs` and `foo/mod.rs` (and a dir `foo/`) name
# the same module, so a doc citing `server.rs` for transport/server/mod.rs or
# `router/matcher/` for router/matcher.rs is not drift.
c1_runtime_dirs='data target node_modules .venv venv'
c1_runtime_files='.tylluan-token tylluan.toml .env registry.json backup-manifest.json claude_desktop_config.json mcp.json mcp_settings.json cline_mcp_settings.json defense-shell.json .tylluan-defense-key'
c1_non_paths='tools/list tools/call resources/list resources/read resources/templates/list prompts/list prompts/get notifications/initialized'
c1_runtime_exts='db sqlite db-wal db-shm'
# Worked examples the docs say are intentionally NOT in the repo (exact
# token). Not a place to park real drift -- fix the doc instead.
#   guilds/builders/plugins/word_count.py -- docs/guides/ADDING_A_GUILD.md:46
#     "The example is intentionally not added to the repository".
c1_examples='guilds/builders/plugins/word_count.py'
# Same policy as Check 2 for ADRs: design docs, research, plans, internal
# notes and archives routinely name files that are PROPOSED or were never
# built, with the "this is a proposal" context paragraphs away from the
# citation. Missing paths there are printed as low-confidence (visible, not
# silent) instead of hard errors. Canonical docs (STATUS/README/AGENTS/
# CLAUDE, docs/guides, docs/concepts, docs/roadmap, ...) stay hard errors.
c1_lowconf_docs='^docs/(reference/adr|architecture|internal|superpowers|reference/research|research|archive)/'
c1_exts='rs py toml json sh md yml yaml ts tsx html css svg lock db'
# hist_regex plus removed/renamed vocabulary; `{7,}` expanded and accented
# letters made byte-tolerant because the awk below runs with LC_ALL=C and
# must also work on mawk (CI) -- no interval expressions there.
c1_skip_regex="${hist_regex/'[0-9a-f]{7,}'/'[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'}|hist..?rico|migr..?|ef..?mera|eliminad|removed|borrad|deleted|renamed|renombrad|retirad|ya no existe|no longer exist|previously"
# Lines that mention a path as a PROPOSAL / plan / thing to create, as a file
# of an external or predecessor project, or as something cleaned up -- not a
# claim that it exists in this repo today. Found by running this check for
# real (2026-10-16): design docs and plans legitimately name files that do not
# exist yet ("Crear: `docs/v1/V1_SCOPE.md`", "Write `host_devmode_refuses.sh`").
c1_skip_regex="$c1_skip_regex|crear|create|a..?adir|implementar|propuest|propone|proposed|si se prefiere|if you add|never created|no existe|does not exist|no hay |predecesor|predecessor|memoria del proyecto|revisor externo|external review|limpieza|elimina|se archiva|si se commitea|escribir|write \`"

c1_tracked=$(mktemp "${TMPDIR:-/tmp}/docs_reality_tracked.XXXXXX")
trap 'rm -f "$c1_tracked"' EXIT
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    git ls-files > "$c1_tracked"
else
    find . -type f -not -path './.git/*' | sed 's#^\./##' > "$c1_tracked"
fi

c1_docs=()
for doc in "${DOCS[@]}"; do
    [ -f "$doc" ] && c1_docs+=("$doc")
done

c1_rc=0
c1_out=""
if [ "${#c1_docs[@]}" -gt 0 ]; then
    c1_out=$(LC_ALL=C awk \
        -v skip_re="$c1_skip_regex" \
        -v exts="$c1_exts" \
        -v rdirs="$c1_runtime_dirs" \
        -v rfiles="$c1_runtime_files" \
        -v rexts="$c1_runtime_exts" \
        -v nonpaths="$c1_non_paths" \
        -v examples="$c1_examples" \
        -v lowconf_re="$c1_lowconf_docs" '
    BEGIN {
        n = split(exts, a, " ");   for (i = 1; i <= n; i++) EXT[a[i]] = 1
        n = split(rdirs, a, " ");  for (i = 1; i <= n; i++) RDIR[a[i]] = 1
        n = split(rfiles, a, " "); for (i = 1; i <= n; i++) RFILE[a[i]] = 1
        n = split(rexts, a, " ");  for (i = 1; i <= n; i++) REXT[a[i]] = 1
        n = split(nonpaths, a, " "); for (i = 1; i <= n; i++) NONPATH[a[i]] = 1
        n = split(examples, a, " "); for (i = 1; i <= n; i++) EXAMPLE[a[i]] = 1
        found = 0
    }
    # Pass 1: tracked paths -> every path suffix of every file and directory.
    FNR == NR {
        n = split($0, s, "/")
        for (k = 1; k <= n; k++) {
            if (k < n) DIRNAME[s[k]] = 1
            if (k == 1 && n > 1) TOPDIR[s[1]] = 1
            t = s[k]; KNOWN[t] = 1
            for (i = k - 1; i >= 1; i--) { t = s[i] "/" t; KNOWN[t] = 1 }
        }
        next
    }
    FNR == 1 { infence = 0 }
    /^[ \t]*(```|~~~)/ { infence = !infence; next }
    infence { next }
    {
        if (tolower($0) ~ skip_re) next
        n = split($0, P, "`")
        # Even-indexed pieces are inside a backtick pair; the last piece is
        # only code if a closing backtick follows it (i < n).
        for (i = 2; i < n; i += 2) judge(P[i])
    }
    function judge(seg,    tok, p, q, ext, first, m, c, k, last) {
        sub(/^[ \t]+/, "", seg)
        if (seg == "") return
        split(seg, W, /[ \t]+/); tok = W[1]
        p = tok
        while (p ~ /^[("'\''\[]/) p = substr(p, 2)
        while (substr(p, 1, 2) == "./") p = substr(p, 3)
        while (substr(p, 1, 3) == "../") p = substr(p, 4)
        if (p ~ /:\/\// || p ~ /^\// || p ~ /::/ || index(p, "...")) return
        if (p ~ /[*<>{}$\\@=|~?%^]/ || p ~ /^-/ || index(p, "\342\200\246")) return
        sub(/#.*$/, "", p)          # #L12 anchors
        sub(/:.*$/, "", p)          # :110, :10-20, :symbol
        while (p ~ /[,;.)\]'\''"!]$/) p = substr(p, 1, length(p) - 1)
        sub(/\/+$/, "", p)          # trailing slash = directory
        if (p == "" || p ~ /[(),;"'\'']/) return
        if (p in NONPATH || p in EXAMPLE) return
        ext = ""
        if (match(p, /\.[A-Za-z0-9-]+$/)) ext = substr(p, RSTART + 1)
        first = p; sub(/\/.*$/, "", first)
        if (index(p, "/") > 0 && !(first in DIRNAME) && !(first in RDIR)) {
            # First component names no directory of this repo: a path inside
            # some other repo/model (e.g. `onnx/int8/decima.json` in a
            # Hugging Face repo), not a claim about this tree.
            return
        }
        if (!(ext in EXT)) {
            # No source extension: judge only `<top-level tracked dir>/...`
            # (skips API routes without a leading slash, `origin/main`, ...).
            if (index(p, "/") == 0) return
            if (!(first in TOPDIR) && !(first in RDIR)) return
        } else if (index(p, "/") == 0 && substr(p, 1, 1) == ".") {
            # `.rs`, `.py`, `.example.toml`: an extension, not a file -- unless
            # it is a known runtime dotfile (handled by RFILE below).
            if (!(p in RFILE)) return
        }
        if (p in KNOWN) return
        if (ext == "rs") { q = p; sub(/\.rs$/, "/mod.rs", q); if (q in KNOWN) return }
        if (ext == "") { if ((p ".rs") in KNOWN) return }
        m = split(p, c, "/"); last = c[m]
        if (last in RFILE || ext in REXT) return
        if (last ~ /^(incident|feedback|project|session|role)_.*\.md$/) return
        for (k = 1; k <= m; k++) if (c[k] in RDIR) return
        if (FILENAME ~ lowconf_re) {
            printf "\342\232\240\357\270\217  low-confidence %s:%d: cita `%s` (path `%s`) que no existe en el repo (doc de diseno/plan/ADR: puede nombrar ficheros propuestos)\n", FILENAME, FNR, tok, p
            return
        }
        printf "\342\235\214 %s:%d: cita `%s` (path `%s`) que no existe en el repo\n", FILENAME, FNR, tok, p
        found++
    }
    END { exit (found > 0) ? 1 : 0 }
    ' "$c1_tracked" "${c1_docs[@]}") || c1_rc=$?
fi
[ -z "$c1_out" ] || printf '%s\n' "$c1_out"
c1_low=$(printf '%s\n' "$c1_out" | grep -c 'low-confidence' || true)
low_conf=$((low_conf + c1_low))
if [ "$c1_rc" -eq 1 ]; then
    problems=1
elif [ "$c1_rc" -ne 0 ]; then
    echo "❌ check_docs_reality.sh: Check 1 (awk) failed with exit $c1_rc -- path check did NOT run"
    problems=1
fi

# ── Check 2: cited ports must match the real port ─────────────────────────
for doc in "${DOCS[@]}"; do
    [ -f "$doc" ] || continue
    while IFS= read -r m; do
        lineno="${m%%:*}"
        tok="${m#*:}"
        case "$tok" in
            arXiv:*) continue ;; # arXiv IDs (:2602.01848) are NOT ports
        esac
        # Check if the full line contains historical/other-instance keywords
        full_line=$(sed -n "${lineno}p" "$doc")
        if echo "$full_line" | grep -qE "$hist_regex"; then
            continue
        fi
        p="${tok#:}"
        # Skip file:line citations (e.g. `main.rs:1859`) that the port regex
        # mismatches as a 4-5 digit port -- only happens for line numbers in
        # that range, which is why it slipped through unnoticed until the
        # fifth external audit round ran this for real (2026-09-27).
        if echo "$full_line" | grep -qE "\.(rs|py|toml|json|sh|md|yml|yaml|ts|tsx|html|css|svg|lock|db):$p\b"; then
            continue
        fi
        # Skip known non-kernel ports (Vite dev server, STUN server, and
        # local LLM backends Tylluan can point at -- llama.cpp default
        # 8080, Ollama default 11434, `decima serve` default 11436 -- cited in
        # ADR-018/021 docs as the EXTERNAL model server, never the kernel itself).
        case "$p" in
            5173|19302|8080|11434|11436) continue ;;
        esac
        if [ "$p" != "$real_port" ]; then
            # ADRs record decisions at a point in time -- old ports there are
            # inherently historical context, report as low-confidence, never
            # a hard error. Same treatment for docs that are *by design*
            # about a second/other kernel instance (not "the" kernel), which
            # a per-line keyword check can't catch reliably because the
            # "this is instance B" context usually lives a few lines above
            # the port mention, not on the same line -- verified by reading
            # each file, fifth external audit round, 2026-09-27.
            case "$doc" in
                docs/reference/adr/*)
                    echo "⚠️  low-confidence $doc:$lineno: cita puerto :$p, el real es :$real_port (ADRs son registros historicos por naturaleza)"
                    low_conf=$((low_conf+1))
                    ;;
                docs/concepts/FEDERATION.md|docs/concepts/FEDERATION_TWO_INSTANCES.md|docs/concepts/ARCHITECTURE_BLUEPRINTS.md|docs/guides/RUNBOOK_RESTORE.md|docs/architecture/spike_inference_mesh_2node_plan.md)
                    echo "⚠️  low-confidence $doc:$lineno: cita puerto :$p, el real es :$real_port (documento describe una segunda instancia/drill por diseño, no el kernel real)"
                    low_conf=$((low_conf+1))
                    ;;
                *)
                    echo "❌ $doc:$lineno: cita puerto :$p, el real es :$real_port"
                    problems=1
                    ;;
            esac
        fi
    done < <(grep -nEo 'arXiv:[0-9]{4,5}|:[0-9]{4,5}\b' "$doc" || true)
done

# ── Check 3: AGENTS.md vs CLAUDE.md version/milestone consistency ────────
# AGENTS.md is the UNIVERSAL file (read by Deep/Mimo/Codex on connect);
# CLAUDE.md is Claude Code-specific. Different audiences, but they must not
# contradict each other on the current version/milestone.
agents_ver=$(grep -E '^## Estado actual' AGENTS.md | head -1 | grep -oE 'v[0-9]+\.[0-9]+(\.[0-9]+)?' | head -1 || true)
claude_ver=$(grep -E '^## Estado actual' CLAUDE.md | head -1 | grep -oE 'v[0-9]+\.[0-9]+(\.[0-9]+)?' | head -1 || true)
if [ -n "$agents_ver" ] && [ -n "$claude_ver" ] && [ "$agents_ver" != "$claude_ver" ]; then
    echo "❌ AGENTS.md cita $agents_ver pero CLAUDE.md cita $claude_ver en '## Estado actual' — los dos archivos se contradicen en la version/milestone actual"
    problems=1
elif [ -z "$agents_ver" ] || [ -z "$claude_ver" ]; then
    echo "⚠️  low-confidence: no se pudo extraer '## Estado actual' de AGENTS.md (${agents_ver:-vacio}) o CLAUDE.md (${claude_ver:-vacio})"
    low_conf=$((low_conf+1))
fi

# ── Check 4: STATUS.md canonical test-count line is internally consistent
#    (MD-6, sentinel de frescura) ────────────────────────────────────────
# check_test_count.sh already verifies README.md's number against a real
# `cargo test` run; check_head_sync.sh verifies the HEAD hash. Neither
# catches the canonical line's own arithmetic being wrong -- exactly the
# recurring bug class MD-6 documents (839/758 in 2026-09-13, 861 vs 867 in
# 2026-09-14, and a real live instance found by hand 2026-09-28: the line
# said "980 total" for "900 kernel lib + 69 link lib + 12 fsrs", which sums
# to 981, not 980). This check makes that specific arithmetic-drift class
# mechanical instead of requiring a human to do the sum by eye.
if [ -f STATUS.md ]; then
    canonical_line=$(grep -m1 '^\*\*HEAD:\*\*' STATUS.md || true)
    if [ -n "$canonical_line" ]; then
        total=$(echo "$canonical_line" | grep -oE '\*\*[0-9]+ total\*\*' | grep -oE '[0-9]+' | head -1)
        kernel=$(echo "$canonical_line" | grep -oE '[0-9]+ kernel lib' | grep -oE '[0-9]+' | head -1)
        link=$(echo "$canonical_line" | grep -oE '[0-9]+ link lib' | grep -oE '[0-9]+' | head -1)
        fsrs=$(echo "$canonical_line" | grep -oE '[0-9]+ fsrs' | grep -oE '[0-9]+' | head -1)
        if [ -n "$total" ] && [ -n "$kernel" ] && [ -n "$link" ] && [ -n "$fsrs" ]; then
            sum=$((kernel + link + fsrs))
            if [ "$sum" != "$total" ]; then
                echo "❌ STATUS.md:1: la línea canónica dice '$total total' pero $kernel kernel + $link link + $fsrs fsrs = $sum — inconsistencia aritmética en la propia cita (MD-6)"
                problems=1
            fi
        else
            echo "⚠️  low-confidence: no se pudieron extraer los 4 números (total/kernel/link/fsrs) de la línea canónica de STATUS.md — formato cambió, revisar a mano"
            low_conf=$((low_conf+1))
        fi
    fi
fi

# ── Check 5: AGENTS.md test-count arithmetic + AGENTS vs STATUS ───────────
# check_test_count.sh validates the numbers against REAL cargo runs. This
# check is the cargo-free layer (grep only): AGENTS.md's own four-number
# sum, plus cross-doc consistency with STATUS.md's canonical line (both
# claim the same three suites, so they must claim the same total). Added
# 2026-10-10 (José: gate AGENTS.md -- closed via the cross-check what
# check 4 alone could not see: STATUS said 1032 total while AGENTS said
# 790 and reality was 1079, each internally "consistent").
if [ -f AGENTS.md ]; then
    agents_tline=$(grep -m1 -E '^\*\*Tests:\*\* [0-9]+ lib tests \(kernel\)' AGENTS.md || true)
    if [ -n "$agents_tline" ]; then
        a_kernel=$(echo "$agents_tline" | grep -oE '[0-9]+ lib tests' | grep -oE '[0-9]+' | head -1)
        a_link=$(echo "$agents_tline" | grep -oE '\+ [0-9]+ \(tylluan-link\)' | grep -oE '[0-9]+' | head -1)
        a_fsrs=$(echo "$agents_tline" | grep -oE '\+ [0-9]+ \(tylluan-fsrs\)' | grep -oE '[0-9]+' | head -1)
        a_total=$(echo "$agents_tline" | grep -oE '= [0-9]+ en verde' | grep -oE '[0-9]+' | head -1)
        if [ -n "$a_kernel" ] && [ -n "$a_link" ] && [ -n "$a_fsrs" ] && [ -n "$a_total" ]; then
            agents_sum=$((a_kernel + a_link + a_fsrs))
            if [ "$agents_sum" != "$a_total" ]; then
                echo "❌ AGENTS.md: la línea **Tests:** dice '$a_total' pero $a_kernel kernel + $a_link link + $a_fsrs fsrs = $agents_sum — inconsistencia aritmética en la propia cita"
                problems=1
            fi
            if [ -f STATUS.md ]; then
                status_tline_no=$(grep -n -m1 -E '^\*\*HEAD:\*\*' STATUS.md | cut -d: -f1 || true)
                status_total=$(grep -m1 -E '^\*\*HEAD:\*\*' STATUS.md | grep -oE '\*\*[0-9]+ total\*\*' | grep -oE '[0-9]+' | head -1 || true)
                if [ -n "$status_total" ] && [ "$status_total" != "$a_total" ]; then
                    echo "❌ STATUS.md:${status_tline_no:-?}: la línea canónica dice '$status_total total' pero AGENTS.md dice '$a_total' — los dos reivindican los mismos 3 suites (kernel+link+fsrs) y no coinciden"
                    problems=1
                fi
            fi
        else
            echo "⚠️  low-confidence: no se pudieron extraer los 4 números (kernel/link/fsrs/total) de la línea **Tests:** de AGENTS.md — formato cambió, revisar a mano"
            low_conf=$((low_conf+1))
        fi
    fi
fi

# ── 5b. CLAUDE.md test-count: arithmetic + agreement with AGENTS.md ─────
# CLAUDE.md claims the same three suites (kernel lib + link lib + fsrs) in
# prose, and NOTHING gated its number: on 2026-11-30 it published 1813 while
# AGENTS.md, README.md and STATUS.md all said 2038, and it is the file Claude
# Code loads first — every new Claude session inherited the wrong figure for
# days. check_test_count.sh validates README.md and AGENTS.md against real
# cargo runs and does not read this file, so this stays the grep-only layer
# (dsh, GO del TL turno 5593; same pattern as check 5).
if [ -f CLAUDE.md ]; then
    claude_tline=$(grep -m1 -E '^\*\*Tests:\*\* [0-9]+ kernel lib' CLAUDE.md || true)
    if [ -n "$claude_tline" ]; then
        c_kernel=$(echo "$claude_tline" | grep -oE '[0-9]+ kernel lib' | grep -oE '[0-9]+' | head -1)
        c_link=$(echo "$claude_tline" | grep -oE '\+ [0-9]+ link lib' | grep -oE '[0-9]+' | head -1)
        c_fsrs=$(echo "$claude_tline" | grep -oE '\+ [0-9]+ fsrs =' | grep -oE '[0-9]+' | head -1)
        c_total=$(echo "$claude_tline" | grep -oE '= [0-9]+ en verde' | grep -oE '[0-9]+' | head -1)
        if [ -n "$c_kernel" ] && [ -n "$c_link" ] && [ -n "$c_fsrs" ] && [ -n "$c_total" ]; then
            claude_sum=$((c_kernel + c_link + c_fsrs))
            if [ "$claude_sum" != "$c_total" ]; then
                echo "❌ CLAUDE.md: la línea **Tests:** dice '$c_total' pero $c_kernel kernel lib + $c_link link lib + $c_fsrs fsrs = $claude_sum — inconsistencia aritmética en la propia cita"
                problems=1
            fi
            if [ -n "${a_total:-}" ] && [ "$c_total" != "$a_total" ]; then
                echo "❌ CLAUDE.md: reclama $c_total tests en verde pero AGENTS.md reclama $a_total — son los mismos 3 suites (kernel+link+fsrs) y publican cifras distintas; la de CLAUDE.md no la vigila check_test_count.sh"
                problems=1
            fi
        else
            echo "⚠️  low-confidence: no se pudieron extraer los 4 números (kernel/link/fsrs/total) de la línea **Tests:** de CLAUDE.md — formato cambió, revisar a mano"
            low_conf=$((low_conf+1))
        fi
    else
        echo "⚠️  low-confidence: CLAUDE.md ya no tiene una línea **Tests:** con el patrón esperado (\"**Tests:** N kernel lib + N link lib + N fsrs = N en verde\") — formato cambió o desapareció"
        low_conf=$((low_conf+1))
    fi
fi

# ── 6. Guild-count claims (2026-10-14) ───────────────────────────────────
# Public docs claimed "46 guilds" while the default routable catalog has 45
# (46 FastMCP modules minus the EXCLUDED_GUILDS spikes in router/catalog.rs);
# the 2026-09-11 incident ("49" vs 46) was the same drift and nothing gated it.
# Real count = Python files exposing FastMCP under guilds/ (not _x / test_x)
# minus EXCLUDED_GUILDS. Only totals >= 30 are judged: smaller numbers in the
# docs are other counts (always-on guilds, categories).
if [ -d guilds ] && [ -f crates/tylluan-kernel/src/router/catalog.rs ]; then
    guild_files=$(grep -rlE 'FastMCP\(' guilds --include='*.py' 2>/dev/null \
        | sed -E 's#.*/##; s#\.py$##' | grep -vE '^(_|test_)' | sort -u | wc -l | tr -d ' ')
    guild_excluded=$(grep -E '^[[:space:]]*const EXCLUDED_GUILDS' crates/tylluan-kernel/src/router/catalog.rs \
        | { grep -oE '"[a-z0-9_]+"' || true; } | wc -l | tr -d ' ')
    guild_real=$((guild_files - guild_excluded))
    for gdoc in README.md README.es.md STATUS.md docs/assets/architecture.svg docs/getting-started/QUICKSTART.md; do
        [ -f "$gdoc" ] || continue
        while IFS=: read -r gline gclaim; do
            [ -n "$gclaim" ] || continue
            gnum=$(echo "$gclaim" | grep -oE '[0-9]+' | head -1)
            if [ "$gnum" -ge 30 ] && [ "$gnum" != "$guild_real" ]; then
                echo "❌ $gdoc:$gline: dice '$gclaim' pero el catálogo enrutable real tiene $guild_real guilds ($guild_files módulos FastMCP − $guild_excluded excluidos)"
                problems=1
            fi
        done < <(
            # STATUS.md carries dated history ("claimed 49 guilds when the real
            # catalog had 46"): only judge its current-state bullets there.
            if [ "$gdoc" = "STATUS.md" ]; then
                grep -noE '^- (\*\*)?[0-9]+ guilds|^- \*\*Guilds:\*\* [0-9]+ m[oó]dulos' "$gdoc" || true
            else
                # T-DSH-20: QUICKSTART phrases it as "45 default routable guilds";
                # README/README.es use "45 guilds" / "(6 tools)" parentheticals.
                grep -noE '[0-9]+ (Python )?(FastMCP )?"?[Gg]uilds"?( de Python)?|\([0-9]+ (tools|herramientas)\)|[0-9]+ default routable guilds|[0-9]+ (tool programs|programas de herramientas)' "$gdoc" || true
            fi
        )
    done
fi

# ── 7. Sovereign tool-count claims (T-DSH-20) ─────────────────────────────
# Misma clase de deriva que el recuento de guilds: QUICKSTART/STATUS/architecture.svg
# dicen "6 sovereign tools". La fuente de verdad es `sovereign_tool_names()` en
# `transport/server/tools.rs` (CONTRACT-01 fija exactamente 6, ADR-021). Solo se
# juzgan las formas con dígito; la prosa ("exactly six tools") queda al lector.
if [ -f crates/tylluan-kernel/src/transport/server/tools.rs ]; then
    tools_real=$(awk '/pub fn sovereign_tool_names/{f=1;next} f&&/^[[:space:]]*\]/{exit} f&&/"tylluan_/{c++} END{print c+0}' \
        crates/tylluan-kernel/src/transport/server/tools.rs)
    for tdoc in docs/getting-started/QUICKSTART.md STATUS.md README.zh.md; do
        [ -f "$tdoc" ] || continue
        while IFS=: read -r tline tclaim; do
            [ -n "$tclaim" ] || continue
            tnum=$(echo "$tclaim" | grep -oE '[0-9]+' | head -1)
            if [ -n "$tnum" ] && [ "$tnum" != "$tools_real" ]; then
                echo "❌ $tdoc:$tline: dice '$tclaim' pero CONTRACT-01 fija $tools_real herramientas soberanas (sovereign_tool_names en tools.rs)"
                problems=1
            fi
        done < <(grep -noE '[0-9]+ (Sovereign|sovereign) (MCP )?[Tt]ools' "$tdoc" || true)
    done
fi

# ── 8. docs/assets: versiones rotuladas y coherencia spec ↔ HTML (H-Y-02) ──
# Hermes (H-Y-02, 2026-11-21): `architecture_interactive.{html,spec.json}` rotulaban
# v0.17.1 con la version real en 0.17.3, citaban lineas de codigo que ya no existian y
# el bloque JSON embebido del HTML se habia separado del spec (un nodo sin fuente,
# `peers`, detras de un `verified: true`). Nada lo vigilaba: `git grep
# architecture_interactive` no daba ni un hit en el repo y este script solo miraba
# `architecture.svg`. La raiz es que el HTML **duplica** los datos del spec, asi que
# corregir uno deja al otro mintiendo en silencio.
# Tres comprobaciones, solo en `docs/assets`:
#   (a) ninguna version rotulada puede ser ANTERIOR a la de Cargo.toml;
#   (b) los componentes y sus fuentes (path+line) del spec y del bloque
#       `archify-source-evidence-data` del HTML deben coincidir, y `referenceCount`
#       debe igualar el numero real de referencias;
#   (c) la `revision` declarada en el spec debe existir en este repo.
PYBIN=$(command -v python3 || command -v python || true)
if [ -f docs/assets/architecture_interactive.spec.json ]; then
    if [ -z "$PYBIN" ]; then
        # H-HER-K-03 (Hermes, T4940): fail-CLOSED. Antes, sin python, la seccion no corria y el
        # gate daba por buena una comprobacion que no habia hecho.
        echo "❌ docs/assets: no hay python3 ni python; no puedo verificar versiones ni el spec (fail-closed)"
        problems=1
    # PYTHONIOENCODING: sin esto, en Windows el print del ❌ revienta con
    # UnicodeEncodeError/cp1252 y el gate muere JUSTO cuando encuentra algo (visto
    # en la prueba roja del 21-nov: no imprimia hallazgos, lanzaba un traceback).
    elif ! PYTHONIOENCODING=utf-8 "$PYBIN" - <<'PY'
import json, re, subprocess, sys
from pathlib import Path

bad = 0


def fail(msg):
    global bad
    print("\u274c " + msg)
    bad += 1


cargo = Path("Cargo.toml").read_text(encoding="utf-8", errors="replace")
m = re.search(r'^version\s*=\s*"(\d+\.\d+\.\d+)"', cargo, re.M)
if not m:
    sys.exit(0)
real_s = m.group(1)
real = tuple(int(x) for x in real_s.split("."))

# (a) versiones rotuladas en docs/assets
for p in sorted(Path("docs/assets").glob("*")):
    if p.suffix.lower() not in (".svg", ".html", ".json"):
        continue
    txt = p.read_text(encoding="utf-8", errors="replace")
    # `(?<![\d.])` y `(?![\d.])`: sin eso, `127.0.0.1` casa como "0.0.1" y el gate
    # marca una IP como version antigua (visto en la prueba del 21-nov con
    # puntos_neuronales_tylluan.*: 5 hallazgos falsos).
    for mm in re.finditer(r'(?<![\d.])v?(0\.\d+\.\d+)(?![\d.])', txt):
        v = tuple(int(x) for x in mm.group(1).split("."))
        if v < real:
            line = txt.count("\n", 0, mm.start()) + 1
            fail("%s:%d: rotula v%s, anterior a Cargo.toml (%s)" % (p, line, mm.group(1), real_s))

spec_p = Path("docs/assets/architecture_interactive.spec.json")
html_p = Path("docs/assets/architecture_interactive.html")
if html_p.exists():
    spec = json.loads(spec_p.read_text(encoding="utf-8"))

    # (b) spec vs bloque JSON embebido del HTML
    html = html_p.read_text(encoding="utf-8", errors="replace")
    mm = re.search(r'<script id="archify-source-evidence-data" type="application/json">(.*?)</script>',
                   html, re.S)
    if not mm:
        fail("no encuentro el bloque archify-source-evidence-data en el HTML")
    else:
        blk = json.loads(mm.group(1))
        refs = blk.get("nodes") or {}
        comp = {c["id"]: (c.get("sources") or []) for c in spec.get("components", [])}
        for cid in comp:
            if cid not in refs:
                fail("componente '%s' del spec sin entrada en el bloque del HTML" % cid)
        for cid in refs:
            if cid not in comp:
                fail("entrada '%s' del bloque del HTML sin componente en el spec" % cid)
        for cid, srcs in comp.items():
            a = [(s.get("path"), s.get("line")) for s in srcs]
            b = [(s.get("path"), s.get("line")) for s in refs.get(cid, [])]
            if a != b:
                fail("'%s': el spec cita %s y el HTML %s" % (cid, a, b))
        total = sum(len(v) for v in refs.values())
        if blk.get("referenceCount") != total:
            fail("referenceCount=%s pero hay %d referencias" % (blk.get("referenceCount"), total))
        # (b2) H-HER-Z-01 (Hermes, T4937): comparar (path, line) no basta si la fuente NO tiene
        # ancla: el bloque decia `verified: true` con 6 de 15 fuentes sin linea. Si se promete
        # verificado, cada fuente tiene que anclarse a una linea concreta.
        for cid, refs_n in refs.items():
            for s in refs_n:
                if s.get("line") is None:
                    fail("'%s': fuente sin ancla (`line`) y el bloque dice verified:true -- %s"
                         % (cid, s.get("path")))
        for cid, srcs in comp.items():
            for s in srcs:
                if s.get("line") is None:
                    fail("'%s': fuente sin ancla (`line`) en el spec -- %s" % (cid, s.get("path")))

    # (c) la revision del spec existe de verdad
    rev = (spec.get("meta", {}).get("repository", {}) or {}).get("revision", "")
    if rev and re.fullmatch(r"[0-9a-f]{40}", rev):
        r = subprocess.run(["git", "cat-file", "-e", rev + "^{commit}"], capture_output=True)
        if r.returncode != 0:
            fail("la revision %s del spec no existe en este repo" % rev[:12])
        else:
            # H-HER-K-01 (Hermes, T4940): existir no basta; tiene que ser ANCESTRO de HEAD, o
            # el diagrama describe codigo que no es el de esta rama.
            anc = subprocess.run(["git", "merge-base", "--is-ancestor", rev, "HEAD"], capture_output=True)
            if anc.returncode != 0:
                fail("la revision %s del spec existe pero NO es ancestro de HEAD" % rev[:12])

    # (d) H-HER-K-02 (Hermes, T4940): comparar spec<->HTML deja pasar un defecto repetido en
    # los dos. Aqui se contrasta cada fuente con el CODIGO: la linea citada tiene que contener
    # el `symbol` declarado. Sin `symbol` en una fuente, no se puede comprobar y se avisa.
    for c in spec.get("components", []):
        for s in (c.get("sources") or []):
            path_s, line_s, sym = s.get("path"), s.get("line"), s.get("symbol")
            if not path_s or line_s is None:
                continue
            if not sym:
                fail("'%s': fuente sin `symbol`; no se puede contrastar con el codigo (%s)"
                     % (c.get("id"), path_s))
                continue
            fp = Path(path_s)
            if not fp.exists():
                fail("'%s': el fichero citado no existe -- %s" % (c.get("id"), path_s))
                continue
            lineas_f = fp.read_text(encoding="utf-8", errors="replace").splitlines()
            if not (0 < int(line_s) <= len(lineas_f)):
                fail("'%s': la linea %s se sale de %s (%d lineas)"
                     % (c.get("id"), line_s, path_s, len(lineas_f)))
                continue
            real = lineas_f[int(line_s) - 1]
            if sym not in real:
                fail("'%s': %s:%s no contiene '%s' (la linea dice: %r)"
                     % (c.get("id"), path_s, line_s, sym, real.strip()[:70]))

sys.exit(1 if bad else 0)
PY
    then
        problems=1
    fi
fi

# ── 9. STATUS.md: lo que dice que devuelve /health (H-HER-K-04) ─────────────
# Hermes (T4940): la seccion 8 solo miraba `docs/assets/*` y `STATUS.md:9` citaba
# `/health` => v0.17.1 mientras Cargo.toml iba por 0.17.3. La cara publica se lee
# primero; si anuncia una version que no es la del codigo, miente con sello de
# verificado. Aqui solo se puede comprobar la VERSION (el commit vivo exigiria
# llamar al kernel, que no existe en CI); eso ya lo vigila `check_head_sync.sh`
# para la linea **HEAD:**.
if [ -f STATUS.md ] && [ -f Cargo.toml ]; then
    real_ver=$(sed -n 's/^version *= *"\([0-9][0-9.]*\)".*/\1/p' Cargo.toml | head -1)
    while IFS=: read -r hline hclaim; do
        [ -n "$hclaim" ] || continue
        hver=$(echo "$hclaim" | grep -oE 'v[0-9]+\.[0-9]+\.[0-9]+' | head -1)
        [ -n "$hver" ] || continue
        if [ "v$real_ver" != "$hver" ]; then
            echo "❌ STATUS.md:$hline: dice que /health devuelve $hver, pero Cargo.toml esta en $real_ver"
            problems=1
        fi
    done < <(grep -nE '/health[^\n]{0,40}(devuelve|returns)' STATUS.md || true)
fi

echo ""
if [ "$problems" -eq 0 ]; then    echo "✅ No doc-path, doc-port or version drift found ($low_conf low-confidence findings suppressed)."
    exit 0
fi

echo "⚠️  Findings above: each needs human/agent triage (this script only reports, never edits)."
exit 1