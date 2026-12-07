#!/usr/bin/env bash
# scripts/pre_push.sh — single local pre-push gate for ANY entrega (U59, TL T6225).
#
# Purpose: run the repo's existing local gates (reuse, no CI duplication) so a
# change is checked BEFORE it reaches the TL:
#   fast static gates (seconds, no cargo): read-routes, STATUS.md HEAD
#     citation, doc reality, markdown links, build inputs, BOM, mojibake,
#     absolute paths, cfg test/dead-code gates, installer order, model catalog
#   rust gates (needs cargo): kernel/link/fsrs test suites tee'd into
#     TYLLUAN_TMC_DIR (so check_test_count.sh reuses them instead of re-running
#     cargo), clippy --all-targets -D warnings on kernel+link, then
#     check_test_count.sh.
#
# Hard rules baked in:
#   - NEVER accepts --no-verify (rejected as an argument) and fails if the
#     tracked pre-push hook no longer runs scripts/verify.sh.
#   - NEVER touches a live kernel / the production port:
#     check_contracts.sh and check_live_kernel_drift.sh are deliberately
#     excluded because they probe the running kernel when one is up.
#   - Fleet build-lock guard: when TYLLUAN_BUILD_LOCK_CMD is set (e.g. the
#     shared cerrojo), cargo only runs if the lock owner equals
#     TYLLUAN_LOCK_OWNER. This script never takes, forces or releases a lock.
#
# Usage:
#   bash scripts/pre_push.sh          # full gate (static + rust)
#   bash scripts/pre_push.sh --fast   # static gates only (doc-only changes;
#                                     # the full gate is still required pre-push)
# Env honored: CARGO_TARGET_DIR, CARGO_BUILD_JOBS (fleet: shared dev target
# dir), TYLLUAN_BUILD_LOCK_CMD + TYLLUAN_LOCK_OWNER (lock guard).
# Exit 0 = every selected gate passed. Non-zero = the output names the rule.
set -uo pipefail
# A git hook run from a linked worktree exports GIT_DIR; never inherit it.
unset $(git rev-parse --local-env-vars)
cd "$(dirname "$0")/.."

FAILED=0
MODE=full
for arg in "$@"; do
    case "$arg" in
        --fast) MODE=fast ;;
        *no-verify*)
            echo "❌ --no-verify is forbidden: a push is never verification-skipped."
            exit 2 ;;
        *) echo "Unknown flag: $arg (expected --fast)"; exit 2 ;;
    esac
done

fail() { echo "❌ $1"; FAILED=1; }
ok()   { echo "✅ $1"; }

echo "── U59 pre-push gate (mode=$MODE) ──"

# ── 0. no-verify guard: the tracked hook must still run verify.sh ──
if grep -qE '^[[:space:]]*(if ! )?bash scripts/verify\.sh' .githooks/pre-push 2>/dev/null; then
    ok 'pre-push hook intact (runs scripts/verify.sh; --no-verify refused by policy)'
else
    fail 'tracked pre-push hook does not run scripts/verify.sh — restore .githooks/pre-push'
fi

# ── 1. fast static gates (no cargo, never touch a live kernel) ──
gate_bash() { if bash "$2"; then ok "$1"; else fail "$1 — run: bash $2"; fi; }
gate_py()   { if "$PY_CMD" "$2"; then ok "$1"; else fail "$1 — run: $PY_CMD $2"; fi; }

PY_CMD=python
for cand in python python3 python.exe .venv/Scripts/python.exe .venv/bin/python; do
    if command -v "$cand" >/dev/null 2>&1 || [ -f "$cand" ]; then PY_CMD=$cand; break; fi
done

gate_bash 'read routes (REVIEW.md third)'            scripts/check_read_routes.sh
gate_bash 'STATUS.md HEAD citation'                  scripts/check_head_sync.sh
gate_bash 'doc path/port/version reality'            scripts/check_docs_reality.sh
gate_py   'markdown relative links'                  scripts/check_doc_links.py
gate_bash 'build inputs (include_str!/Dockerfile)'   scripts/check_build_inputs.sh
gate_bash 'UTF-8 BOM'                                scripts/check_bom.sh
gate_bash 'mojibake'                                 scripts/check_mojibake.sh
gate_bash 'absolute paths (report-only)'             scripts/no-absolute-paths.sh
gate_py   'no OS-gated #[test] (REGLA 13)'           scripts/check_cfg_test_gate.py
gate_py   'cross-platform dead_code heuristic'       scripts/check_cfg_deadcode.py
gate_py   'installer order (venv before kernel)'     scripts/check_installer_order.py
gate_py   'model catalog (no chat/HF URLs in Rust)'  scripts/check_model_catalog.py
# report-only by design (ADR-013), same as in verify.sh: never blocks
if bash scripts/check_no_predation.sh; then
    ok 'non-predation (ADR-013, report-only)'
else
    echo '⚠️  non-predation reported findings — report-only, does not block'
fi
# EXCLUDED on purpose: check_contracts.sh and check_live_kernel_drift.sh probe
# the live kernel when one is running; a pre-push gate must never touch it.

# ── 2. rust gates ──
rust_gates() {
    if command -v rustup >/dev/null 2>&1; then RUST_CARGO='rustup run 1.99.1 cargo'
    elif command -v rustup.exe >/dev/null 2>&1; then RUST_CARGO='rustup.exe run 1.99.1 cargo'
    else RUST_CARGO=cargo; fi
    TMC=$(mktemp -d "${TMPDIR:-/tmp}/tylluan-prepush.XXXXXXXX")
    export TYLLUAN_TMC_DIR=$TMC
    trap 'rm -rf "$TMC"' EXIT
    $RUST_CARGO test -p tylluan-kernel --lib 2>&1 | tee "$TMC/kernel_lib.log"         && ok 'cargo test -p tylluan-kernel --lib' || fail 'cargo test -p tylluan-kernel --lib'
    $RUST_CARGO test -p tylluan-link --lib --tests 2>&1 | tee "$TMC/link_all.log"         && ok 'cargo test -p tylluan-link --lib --tests' || fail 'cargo test -p tylluan-link --lib --tests'
    $RUST_CARGO test -p tylluan-fsrs 2>&1 | tee "$TMC/fsrs_all.log"         && ok 'cargo test -p tylluan-fsrs' || fail 'cargo test -p tylluan-fsrs'
    if $RUST_CARGO clippy -p tylluan-kernel -p tylluan-link --all-targets -- -D warnings; then
        ok 'clippy --all-targets -D warnings (kernel+link)'
    else
        fail 'clippy --all-targets -D warnings (kernel+link) — e.g. unused import'
    fi
    if bash scripts/check_test_count.sh; then
        ok 'test counts README/AGENTS vs reality (check_test_count.sh, reuse mode)'
    else
        fail 'test counts drift — run: scripts/check_test_count.sh --fix'
    fi
}

if [ "$MODE" = fast ]; then
    echo '── rust gates skipped (--fast); full mode is required before push ──'
elif ! command -v cargo >/dev/null 2>&1 && ! command -v cargo.exe >/dev/null 2>&1; then
    fail 'cargo not found — rust gates cannot run'
elif [ -n "${TYLLUAN_BUILD_LOCK_CMD:-}" ]; then
    owner=$($TYLLUAN_BUILD_LOCK_CMD quien 2>/dev/null | head -1 | awk '{print $1}')
    if [ -z "${TYLLUAN_LOCK_OWNER:-}" ] || [ "$owner" != "$TYLLUAN_LOCK_OWNER" ]; then
        fail "build lock held by '$(echo "$owner" | head -c 40)' — take the lock as yourself and export TYLLUAN_LOCK_OWNER (this script never touches a foreign lock)"
    elif [ "$FAILED" = 1 ]; then
        echo '── rust gates skipped: a fast gate already failed ──'
    else
        ok "build lock owner=$owner"
        rust_gates
    fi
elif [ "$FAILED" = 1 ]; then
    echo '── rust gates skipped: a fast gate already failed ──'
else
    rust_gates
fi

echo
if [ "$FAILED" = 0 ]; then
    echo '✅ pre-push gate passed'
    exit 0
else
    echo '❌ pre-push gate FAILED — see the ❌ lines above'
    exit 1
fi
