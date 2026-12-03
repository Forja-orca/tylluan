#!/usr/bin/env bash
# G3 Gate: Dead code + stale tests detection
# Reports public Rust items that appear unused and test functions with no assertions.
# Heuristic, name-based grep (like check_dead_config.sh) -- not real type-aware analysis.
# False negatives expected (common names hide behind unrelated usage), false positives
# are the failure mode to avoid since this runs in CI on every push.
# Report-only by default (exit 0 even when suspects found) -- promote to blocking
# only once the suspect list has been triaged and is stable.
#
# Usage: scripts/check_dead_code_tests.sh [--strict]
# Default: always exits 0, prints suspects as a report.
# --strict: exits 1 if any suspect is found (for future promotion to blocking CI gate).

set -euo pipefail

# guard every rg call below failed silently when rg was missing from PATH: the
# process substitution in the pub-module scan swallows its exit status ('set -e'
# does not see process substitutions), and the file scan ends with '2>/dev/null ||
# true'. A shell without rg therefore produced
#   Checking 0 public modules for usage...
#   Checking 0 test file(s) with #[test]...
#   No dead code suspects or stale tests found.        with exit 0
# -- a clean verdict from zero files examined, the very failure mode the comment at
# :74-82 says was already fixed. Measured without touching production: WSL2 (no rg
# on PATH) and Git Bash with rg stripped from PATH; deep and deep2 reproduced it
# independently. CI installs ripgrep, so the false green only misleads agents and
# developers running the gate locally.
# Exit 2 = tooling failure, distinct from exit 1 (--strict found suspects): the
# report-only contract of this gate is unchanged.
if ! command -v rg >/dev/null 2>&1; then
    echo "ERROR: ripgrep (rg) is not available in PATH." >&2
    echo "       Refusing to report a clean tree: every scan below would examine 0 files and exit 0." >&2
    exit 2
fi
cd "$(dirname "$0")/.."

SRC_DIR="crates/tylluan-kernel/src"
TEST_DIR="crates/tylluan-kernel/tests"

echo "Scanning for dead code + stale tests in $SRC_DIR..."
echo ""

suspects=()
stale_tests=()
scan_errors=()               # A-034: scans that could not run at all -- never a clean verdict
stale_test_files_scanned=0   # A-034: how many #[test] files the stale-test scan actually opened

# --- Dead code detection: public modules that are never re-exported or used ---
# Check each public module in lib.rs to see if it's actually used anywhere.
# This is fast and has fewer false positives than function-level analysis.

mapfile -t pub_mods < <(rg -N "^\s*pub mod\s+[a-z_][a-z0-9_]*\s*;" "$SRC_DIR/lib.rs" | sed -E 's/.*pub mod\s+([a-z_][a-z0-9_]*)\s*;.*/\1/')

echo "Checking ${#pub_mods[@]} public modules for usage..."
# A-034: an empty module list means the scan did not run (lib.rs missing, or rg
# failing inside a process substitution whose status 'set -e' never sees) -- it does
# not mean the crate has no public modules.
if [ "${#pub_mods[@]}" -eq 0 ]; then
    scan_errors+=("0 pub modules parsed from $SRC_DIR/lib.rs (missing file or failed scan)")
    echo "  ERROR: 0 public modules parsed from $SRC_DIR/lib.rs -- the scan could not run." >&2
fi

for mod in "${pub_mods[@]}"; do
    # Count usages: `use crate::mod`, `use super::mod`, `crate::mod::`, `super::mod::`, `mod::`
    total_hits=$(rg -c "(^|\s)(crate|super)::${mod}::|(^|\s)${mod}::" "$SRC_DIR" --type rust 2>/dev/null || echo 0)
    total_hits=$(echo "$total_hits" | awk -F: '{sum+=$2} END {print sum+0}')

    # Also check tests directory
    if [ -d "$TEST_DIR" ]; then
        test_hits=$(rg -c "(^|\s)(crate|super)::${mod}::|(^|\s)${mod}::" "$TEST_DIR" --type rust 2>/dev/null || echo 0)
        test_hits=$(echo "$test_hits" | awk -F: '{sum+=$2} END {print sum+0}')
        total_hits=$((total_hits + test_hits))
    fi

    if [ "$total_hits" -eq 0 ]; then
        suspects+=("pub mod $mod (in lib.rs)")
        echo "⚠️  'pub mod $mod' — declared in lib.rs but never imported/used anywhere (0 hits in src/ + tests/)."
    else
        echo "✅ 'pub mod $mod' — used ($total_hits hits)."
    fi
done

# --- Dead code detection: .rs files that exist but are not included in module tree ---
# SKIPPED: too slow and redundant with module usage check above.
# The module usage check already catches unused public modules.
# Orphan files would only exist if someone creates a .rs file but forgets to declare it,
# which cargo would already error on (unused crate root item).
# echo ""
# echo "Checking for orphan .rs files (not in module tree)..."

# --- Stale tests detection: test functions with no assertions ---
# Only check test files (fast, focused).

if [ -d "$TEST_DIR" ]; then
    TEST_SCAN_DIRS=("$TEST_DIR")
else
    TEST_SCAN_DIRS=()
fi
# A-034: the 'if [ -d ]' above silently scans nothing when TEST_DIR is absent. That
# is the same disease: a missing input must be an error, not a clean verdict.
if [ "${#TEST_SCAN_DIRS[@]}" -eq 0 ]; then
    scan_errors+=("no test scan directory: $TEST_DIR does not exist")
    echo "  ERROR: $TEST_DIR does not exist -- the stale-test scan has no input." >&2
fi

echo ""
echo "Checking for stale tests (no assertions) in test files..."

# Per-file iteration, not per-function reverse lookup: the previous approach
# tried to find "which file contains function X" via a single-line regex
# `#\[test\].*fn X\s*\(`, which silently fails whenever `#[test]` and `fn` sit
# on separate lines (the common case with nested `mod foo_test { #[test] fn
# foo() ... } }`, e.g. dump_catalog_test.rs) -- rg without -U doesn't match
# across lines, so the lookup returned 0 files with 0 crashes and 0 findings,
# looking clean while checking nothing. Iterating files directly and
# extracting each file's own test fn names via `-A 1` context (proven to work
# across the #[test]/fn line split) has no such blind spot.
check_stale_tests_in() {
    local dir="$1"
    local label="$2"
    # A-034: a missing scan directory means nothing was scanned. An empty file list
    # is only a tooling failure when it happens in EVERY scanned directory at once
    # (a crate may legitimately have no inline tests in src/), so the count is
    # accumulated here and judged once, after all scan directories ran.
    if [ ! -d "$dir" ]; then
        scan_errors+=("$label directory '$dir' does not exist")
        echo "  ERROR: $label directory '$dir' does not exist -- nothing was scanned." >&2
        return
    fi
    mapfile -t files < <(rg -l "#\[test\]" "$dir" --type rust 2>/dev/null || true)
    echo "  Checking ${#files[@]} $label file(s) with #[test]..."
    if [ "${#files[@]}" -eq 0 ]; then
        echo "  WARNING: 0 $label file(s) with #[test] under '$dir'. If that happens in
        every scan directory the scan did not run and the gate exits 2." >&2
    fi
    stale_test_files_scanned=$((stale_test_files_scanned + ${#files[@]}))
    for f in "${files[@]}"; do
        mapfile -t fns_in_file < <(rg -N "#\[test\]" "$f" -A 1 | rg "fn [a-z_][a-z0-9_]*\s*\(" | sed -E 's/.*fn ([a-z_][a-z0-9_]*)\s*\(.*/\1/' | sort -u)
        if rg -q "assert!|assert_eq!|assert_ne!|debug_assert!" "$f"; then
            echo "    OK: $f has assertions (${#fns_in_file[@]} test fn(s))"
        else
            for fn in "${fns_in_file[@]}"; do
                stale_tests+=("$fn (in $f)")
                echo "⚠️  Test '$fn' in $f — file has no assertion macros (assert!, assert_eq!, assert_ne!, debug_assert!)."
            done
        fi
    done
}

echo ""
echo "Checking for stale tests (no assertions) in test files..."
for scan_dir in "${TEST_SCAN_DIRS[@]}"; do
    check_stale_tests_in "$scan_dir" "test"
done

echo ""
echo "Checking for stale inline tests in src/..."
check_stale_tests_in "$SRC_DIR" "src"

echo ""
echo "=== SUMMARY ==="


# A-034: a scan that examined nothing is NOT a pass. Checked before the clean
# verdict, so a broken scan can never reach the green line. Both scans together
# opening zero #[test] files is a tooling failure, not a healthy tree: this gate is
# hardcoded to crates/tylluan-kernel, which has inline tests in src/ and integration
# tests in tests/ (measured on main 8e4cbdb4: 143 src files and 54 test files with
# #[test]).
if [ "${#scan_errors[@]}" -eq 0 ] && [ "$stale_test_files_scanned" -eq 0 ]; then
    scan_errors+=("0 file(s) with #[test] opened by the stale-test scan across every scan directory")
fi
if [ "${#scan_errors[@]}" -gt 0 ]; then
    echo "Gate could not complete its scans (${#scan_errors[@]} problem(s)) -- this is NOT a clean result:"
    for e in "${scan_errors[@]}"; do
        echo "  - $e"
    done
    echo "Exit 2: tooling/scan failure, distinct from report-only suspects."
    exit 2
fi
if [ "${#suspects[@]}" -eq 0 ] && [ "${#stale_tests[@]}" -eq 0 ]; then
    echo "✅ No dead code suspects or stale tests found."
    exit 0
fi

if [ "${#suspects[@]}" -gt 0 ]; then
    echo "Dead code suspects (${#suspects[@]}):"
    for s in "${suspects[@]}"; do
        echo "  - $s"
    done
fi

if [ "${#stale_tests[@]}" -gt 0 ]; then
    echo "Stale tests (${#stale_tests[@]}):"
    for s in "${stale_tests[@]}"; do
        echo "  - $s"
    done
fi

echo ""
echo "Known false positive patterns (not auto-excluded, require human review):"
echo "  - Modules used only via conditional compilation (cfg gates)"
echo "  - Modules only used in tests/ that aren't scanned (add to TEST_SCAN_DIRS)"
echo "  - Test helper functions named like test_* but not #[test]"
echo "  - Tests that only test panic behavior (no explicit assertion needed)"

if [ "${1:-}" = "--strict" ]; then
    exit 1
fi
exit 0