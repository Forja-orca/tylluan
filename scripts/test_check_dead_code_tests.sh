#!/usr/bin/env bash
# scripts/test_check_dead_code_tests.sh -- fixtures for the G3 dead-code/stale-test
# gate (A-034, 2026-12-02, dsh).
#
# Why this exists: the gate certified a clean tree after examining ZERO files.
# Measured twice without touching production -- WSL2 and Git Bash, neither has rg on
# PATH -- both printed:
#     Checking 0 public modules for usage...
#     Checking 0 test file(s) with #[test]...
#     No dead code suspects or stale tests found.        exit 0
# The failure is silent because 'rg' failing inside a process substitution is never
# seen by 'set -euo pipefail', and the file scan ends with '2>/dev/null || true'. CI
# installs ripgrep, so only local runs (agents and developers) get the false green.
#
# Fixtures (each builds a throwaway tree under mktemp, copies the LIVE gate into
# <tree>/scripts/ because the gate cd's to its own parent, runs it, asserts the exit
# code; the real checkout, its refs and its working tree are never modified):
#
#   F1  rg absent from PATH                       -> exit 2  (tooling failure)
#   F2  rg present, tree with no #[test] file     -> exit 2  (0 scanned is not a pass)
#   F3  rg present, healthy tree                  -> exit 0
#   F4  one test file without assertions          -> exit 0  (report-only preserved)
#   F5  same tree, --strict                       -> exit 1  (suspects, not tooling)
#   F6  src/lib.rs missing                        -> exit 2
#   F7  tests/ directory absent             -> exit 2  (the :65-69 silent skip)
#
# Hermetic: no network, no cargo, no kernel, nothing outside the temp dirs.
# If ripgrep is unavailable, F2-F6 cannot be exercised: the fixture says so out loud
# and exits 2 rather than reporting a pass it did not measure.
#
# Usage: scripts/test_check_dead_code_tests.sh
# Exit 0 = every fixture behaved as specified. Exit 1 = a fixture disagreed.
# Exit 2 = the harness itself could not run (gate missing, or rg missing for F2-F6).

set -uo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
GATE_SRC="$REPO_ROOT/scripts/check_dead_code_tests.sh"
if [ ! -f "$GATE_SRC" ]; then
    echo "ERROR: $GATE_SRC not found -- run from the repo root."
    exit 2
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
fails=0

ok()   { echo "  OK   $*"; }
bad()  { echo "  FAIL $*"; fails=$((fails + 1)); }

# make_tree <name> <lib.rs body> <tests body or ''> <src file body>
make_tree() {
    local name="$1" lib="$2" tests="$3" extra_src="$4"
    local root="$WORK/$name"
    mkdir -p "$root/scripts" "$root/crates/tylluan-kernel/src" "$root/crates/tylluan-kernel/tests"
    cp "$GATE_SRC" "$root/scripts/check_dead_code_tests.sh"
    if [ -n "$lib" ]; then printf '%s\n' "$lib" > "$root/crates/tylluan-kernel/src/lib.rs"; fi
    if [ -n "$extra_src" ]; then printf '%s\n' "$extra_src" > "$root/crates/tylluan-kernel/src/alpha.rs"; fi
    if [ -n "$tests" ]; then printf '%s\n' "$tests" > "$root/crates/tylluan-kernel/tests/a.rs"; fi
    echo "$root"
}

run_gate() { # run_gate <tree> [extra args...] -> prints rc, log at $LOG
    local tree="$1"; shift
    LOG="$WORK/last.log"
    bash "$tree/scripts/check_dead_code_tests.sh" "$@" > "$LOG" 2>&1
    echo $?
}

assert_rc() { # assert_rc <label> <expected> <actual> <substring>|''
    local label="$1" want="$2" got="$3" needle="$4"
    if [ "$want" != "$got" ]; then
        bad "$label: exit $got, expected $want (log: $(head -c 200 "$LOG" | tr '\n' ' '))"
    elif [ -n "$needle" ] && ! grep -q "$needle" "$LOG"; then
        bad "$label: exit $want but output lacks '$needle'"
    else
        ok "$label: exit $want"
    fi
}

echo "=== F1: rg absent from PATH must NOT certify a clean tree ==="
NOBIN="$WORK/bin-empty"
mkdir -p "$NOBIN"
# The gate runs 'dirname' (in a command substitution) before it reaches the guard,
# and F1 strips PATH, so the interpreter itself has to be invoked by absolute path.
BASH_ABS="$(command -v bash)"
if command -v dirname >/dev/null 2>&1; then cp "$(command -v dirname)" "$NOBIN/dirname"; fi
F1="$(make_tree f1 'pub mod alpha;' '' 'pub fn x() {}')"
LOG="$WORK/last.log"
PATH="$NOBIN" "$BASH_ABS" "$F1/scripts/check_dead_code_tests.sh" > "$LOG" 2>&1
rc=$?
assert_rc "F1 rg ausente" 2 "$rc" "ripgrep"
if grep -q "No dead code suspects or stale tests found" "$LOG"; then
    bad "F1: the clean verdict was printed anyway"
fi

if ! command -v rg >/dev/null 2>&1; then
    echo ""
    echo "=== F2-F7 SKIPPED: ripgrep is not available in this shell ==="
    echo "    The fixtures that need a real rg cannot be exercised here. This harness"
    echo "    refuses to report a pass it did not measure (that is A-034 itself)."
    echo "    Re-run in a shell WITH rg (CI installs it) to cover F2-F7."
    if [ "$fails" -gt 0 ]; then echo "RESULT: $fails fixture(s) failed"; exit 1; fi
    echo "RESULT: F1 verified, F2-F7 not measured -- exit 2 to say so out loud"
    exit 2
fi

echo "=== F2: rg present, tree with zero #[test] files ==="
F2="$(make_tree f2 'pub mod alpha;' '' 'pub fn x() {} use crate::alpha::x;')"
assert_rc "F2 cero ficheros de test" 2 "$(run_gate "$F2")" "NOT a clean result"

echo "=== F3: healthy tree ==="
F3="$(make_tree f3 'pub mod alpha;' '#[test]'."'"'fn t() { assert!(true); }'"'"'' 'pub fn x() {} pub use crate::alpha::x;')"
assert_rc "F3 arbol sano" 0 "$(run_gate "$F3")" "Checking 1 test file"

echo "=== F4: stale test (no assertions) stays report-only ==="
F4="$(make_tree f4 'pub mod alpha;' '#[test]'."'"'fn t() { println!("no assertion"); }'"'"'' 'pub fn x() {}')"
assert_rc "F4 test sin aserciones" 0 "$(run_gate "$F4")" "Stale tests"

echo "=== F5: same tree with --strict exits 1 (suspects, not tooling) ==="
assert_rc "F5 --strict" 1 "$(run_gate "$F4" --strict)" "Stale tests"

echo "=== F6: src/lib.rs missing ==="
F6="$(make_tree f6 '' '#[test]'."'"'fn t() { assert!(true); }'"'"'' '')"
assert_rc "F6 lib.rs ausente" 2 "$(run_gate "$F6")" "NOT a clean result"

echo "=== F7: tests/ directory absent (the silent skip at :65-69) ==="
# tests/ gone, but src/ still has an inline #[test]: only the missing-scan-directory
F7="$(make_tree f7 'pub mod alpha;' '' 'pub fn x() {} #[cfg(test)] mod t { #[test] fn tt() { assert!(true); } }')"
rm -rf "$F7/crates/tylluan-kernel/tests"
if [ -d "$F7/crates/tylluan-kernel/tests" ]; then bad "F7: no se pudo borrar el directorio tests del arbol de prueba"; fi
assert_rc "F7 directorio tests ausente" 2 "$(run_gate "$F7")" "does not exist"

echo ""
if [ "$fails" -gt 0 ]; then echo "RESULT: $fails fixture(s) failed"; exit 1; fi
echo "RESULT: all 7 fixtures behaved as specified"
exit 0
