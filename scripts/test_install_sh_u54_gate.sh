#!/usr/bin/env bash
# scripts/test_install_sh_u54_gate.sh -- fixtures for install.sh's U54 health
# gate (U-SMOKE, T6589, 2026-12-11).
#
# Why this exists: on Ubuntu with Python < 3.11 (ubuntu-22.04 ships 3.10)
# install.sh deliberately skips creating ~/.tylluan/.venv, so the always_on
# Python guilds stay down and /health reports guilds_down=[...] -- and the U54
# gate used to `fail` the whole install for that. The fix: when the installer
# itself skipped the guild deps (U54_GUILD_DEPS_SKIPPED=1), a non-empty
# guilds_down at the last poll is ACCEPTED (kernel up, memory works; the caller
# already warns because readiness!=ok). Without the marker the gate must stay
# strict, and readiness=failed must stay a failure even with the marker.
#
# These fixtures extract the LIVE gate from install.sh via the U54-GATE-BEGIN/
# U54-GATE-END markers (so the test runs the real code, not a copy) into a
# mktemp file and source it. Hermetic: no network, no cargo, no writes outside
# the temp dir; the repo checkout is only read.
#
# Cases:
#   C1 readiness=ok                       -> accept
#   C2 pre-D212 body (no readiness), 200  -> accept (compat)
#   C3 degraded + guilds_down, no marker  -> fail   (U54 contract preserved)
#   C4 degraded + guilds_down, marker=1   -> accept (the T6589 red->green case)
#   C5 readiness=failed + marker=1        -> fail   (kernel-level failure)
#   C6 mid-poll (poll<max)                -> wait
set -u
REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
INSTALL_SH="${REPO_ROOT}/install.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/u54gate.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

sed -n '/# U54-GATE-BEGIN/,/# U54-GATE-END/p' "$INSTALL_SH" > "$TMP/gate.sh"
# shellcheck disable=SC1091
source "$TMP/gate.sh"

fails=0
check() { # name expected_gate  (reads globals set by caller)
  local name="$1" expected="$2" got
  got=$(u54_health_gate)
  if [ "$got" = "$expected" ]; then
    printf 'ok   %s -> %s\n' "$name" "$got"
  else
    printf 'FAIL %s -> got [%s] want [%s]\n' "$name" "$got" "$expected"
    fails=$((fails+1))
  fi
}

BODY_OK='{"status":"ok","readiness":"ok","guilds_down":[]}'
BODY_OLD='{"status":"ok"}'
BODY_DOWN='{"status":"ok","readiness":"degraded","guilds_down":["bash","filesystem"]}'
BODY_FAILED='{"status":"ok","readiness":"failed","guilds_down":["bash"]}'

# C1
HEALTH_BODY="$BODY_OK"; HEALTH_CODE=200; POLL=1; POLL_MAX=30; unset U54_GUILD_DEPS_SKIPPED || true
check C1_ok accept
# C2 (pre-D212 compat)
HEALTH_BODY="$BODY_OLD"; HEALTH_CODE=200; POLL=1; POLL_MAX=30
check C2_preD212 accept
# C3 strict without marker (last poll)
HEALTH_BODY="$BODY_DOWN"; HEALTH_CODE=200; POLL=30; POLL_MAX=30; unset U54_GUILD_DEPS_SKIPPED || true
G=$(u54_health_gate); case "$G" in fail*) printf 'ok   C3_strict_no_marker -> %s\n' "$G";; *) printf 'FAIL C3_strict_no_marker -> got [%s] want [fail...]\n' "$G"; fails=$((fails+1));; esac
# C4 marker set (T6589: was fail before the fix, must be accept after)
HEALTH_BODY="$BODY_DOWN"; HEALTH_CODE=200; POLL=30; POLL_MAX=30; U54_GUILD_DEPS_SKIPPED=1
check C4_skipped_deps accept
# C5 readiness=failed stays fail even with marker
HEALTH_BODY="$BODY_FAILED"; HEALTH_CODE=200; POLL=30; POLL_MAX=30; U54_GUILD_DEPS_SKIPPED=1
G=$(u54_health_gate); case "$G" in fail*) printf 'ok   C5_failed_stays_fail -> %s\n' "$G";; *) printf 'FAIL C5_failed_stays_fail -> got [%s] want [fail...]\n' "$G"; fails=$((fails+1));; esac
# C6 mid-poll waits
HEALTH_BODY="$BODY_DOWN"; HEALTH_CODE=200; POLL=5; POLL_MAX=30; U54_GUILD_DEPS_SKIPPED=1
check C6_midpoll wait

if [ "$fails" -gt 0 ]; then
  echo "u54 gate fixtures: $fails FAILED"
  exit 1
fi
echo "u54 gate fixtures: all ok"
exit 0