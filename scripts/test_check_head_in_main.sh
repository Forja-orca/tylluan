#!/usr/bin/env bash
# U40 v2: STATUS.md HEAD citation must be ancestor of main only when on main/CI push to main.
# Case 1: PR/feature branch citing non-main HEAD => PASS.
# Case 2: on main, citing HEAD that is not ancestor of origin/main => FAIL.
# Case 3: detached HEAD + CI push to main (GITHUB_EVENT_NAME=push, GITHUB_REF_NAME=main) citing a HEAD outside origin/main => FAIL.
# Mutation: remove enforce_main_ancestor gate/check => case 2 still fails? No - case 2 must be caught by new check.
set -euo pipefail
# El CI exporta GITHUB_* del push real; cada caso fija las suyas.
unset GITHUB_EVENT_NAME GITHUB_REF_NAME
cd "$(dirname "$0")/.."

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

mk_status() {
  printf "**HEAD:** \`%s\` - **1 total** lib green (1 kernel lib + 0 link lib + 0 fsrs)\n" "$1" > STATUS.md
}

REPO="$TMP/repo-pr"
git init -q "$REPO"
cd "$REPO"
git config user.email test@test
git config user.name test
echo base > f.txt; git add f.txt; git commit -qm base
git branch -M main
git update-ref refs/remotes/origin/main HEAD
git checkout -qb feature
echo feat > f.txt; git commit -qam feat
FEAT=$(git rev-parse --short=7 HEAD)
mk_status "$FEAT"
mkdir -p scripts
cp "$OLDPWD/scripts/check_head_sync.sh" scripts/check_head_sync.sh
chmod +x scripts/check_head_sync.sh
set +e
OUT=$(bash scripts/check_head_sync.sh 2>&1); RC=$?
set -e
if [ "$RC" -ne 0 ]; then
  echo "FAIL[pr_branch]: expected rc=0 got rc=$RC"; echo "$OUT"; exit 1
fi

cd "$OLDPWD"
REPO2="$TMP/repo-main"
git init -q "$REPO2"
cd "$REPO2"
git config user.email test@test
git config user.name test
echo base > f.txt; git add f.txt; git commit -qm base
git branch -M main
BASE=$(git rev-parse --short=7 HEAD)
git update-ref refs/remotes/origin/main "$BASE"
echo next > f.txt; git commit -qam next
NEXT=$(git rev-parse --short=7 HEAD)
mk_status "$NEXT"
mkdir -p scripts
cp "$OLDPWD/scripts/check_head_sync.sh" scripts/check_head_sync.sh
chmod +x scripts/check_head_sync.sh
set +e
OUT=$(bash scripts/check_head_sync.sh 2>&1); RC=$?
set -e
if [ "$RC" -eq 0 ]; then
  echo "FAIL[main_foreign]: expected rc!=0 got rc=0"; echo "$OUT"; exit 1
fi
echo "$OUT" | grep -q "not an ancestor of origin/main" || {
  echo "FAIL[main_foreign]: expected origin/main ancestor message"; echo "$OUT"; exit 1
}

# Case 3: detached HEAD + CI push to main (GITHUB_EVENT_NAME=push, GITHUB_REF_NAME=main)
# citing a HEAD outside origin/main => must FAIL (CI route of the enforce gate).
cd "$OLDPWD"
REPO3="$TMP/repo-detached"
git init -q "$REPO3"
cd "$REPO3"
git config user.email test@test
git config user.name test
echo base > f.txt; git add f.txt; git commit -qm base
git branch -M main
BASE=$(git rev-parse --short=7 HEAD)
git update-ref refs/remotes/origin/main "$BASE"
echo next > f.txt; git commit -qam next
NEXT=$(git rev-parse --short=7 HEAD)
mk_status "$NEXT"
mkdir -p scripts
cp "$OLDPWD/scripts/check_head_sync.sh" scripts/check_head_sync.sh
chmod +x scripts/check_head_sync.sh
git checkout --detach
set +e
OUT=$(GITHUB_EVENT_NAME=push GITHUB_REF_NAME=main bash scripts/check_head_sync.sh 2>&1); RC=$?
set -e
if [ "$RC" -eq 0 ]; then
  echo "FAIL[ci_push_detached]: expected rc!=0 got rc=0"; echo "$OUT"; exit 1
fi
echo "$OUT" | grep -q "not an ancestor of origin/main" || {
  echo "FAIL[ci_push_detached]: expected origin/main ancestor message"; echo "$OUT"; exit 1
}

echo "OK"
