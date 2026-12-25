#!/usr/bin/env bash
# Prueba verify_provenance_attestation de install.sh con un `gh` simulado.
# Casos: sin gh / gh sin sesion (exit 4) / gh con sesion y verify falla / gh con sesion y verify ok.
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FN="$(sed -n '/^# BEGIN verify_provenance_attestation/,/^# END verify_provenance_attestation/p' "$ROOT/install.sh")"
[ -n "$FN" ] || { echo "FALLO: no encuentro la funcion en install.sh"; exit 2; }
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
FAILS=0
run_case() { # nombre auth_exit verify_exit esperado_exit esperado_texto [sin_gh]
  local name="$1" auth="$2" ver="$3" want="$4" text="$5" nogh="${6:-}"
  local bin="$WORK/bin_$name"; mkdir -p "$bin"
  if [ -z "$nogh" ]; then
    cat > "$bin/gh" <<GH
#!/bin/sh
case "\$1" in
  auth) [ "$auth" = 0 ] || echo "To get started with GitHub CLI, please run:  gh auth login" >&2; exit $auth ;;
  attestation) [ "$ver" = 0 ] || echo "verification failed: no attestations found" >&2; exit $ver ;;
esac
GH
    chmod +x "$bin/gh"
  fi
  : > "$WORK/tarball.tgz"
  local out rc case_path="$bin:/usr/bin:/bin"
  if [ -n "$nogh" ]; then
    # Aislar de verdad: si el anfitrion tiene gh en /usr/bin, el caso
    # "sin gh" debe seguir sin verlo. Solo rm (lo usa la funcion al abortar).
    ln -s "$(command -v rm)" "$bin/rm"
    ln -s "$(command -v bash)" "$bin/bash"
    case_path="$bin"
  fi
  out=$( PATH="$case_path" bash -c '
    set -euo pipefail; REPO=Forja-orca/tylluan
    say() { printf "%s\n" "$*" >&2; }; warn() { printf "%s\n" "$*" >&2; }; err() { printf "%s\n" "$*" >&2; exit 1; }
    '"$FN"'
    verify_provenance_attestation "'"$WORK"'/tarball.tgz"; echo CONTINUA' 2>&1 ); rc=$?
  local got_cont=no; echo "$out" | grep -q '^CONTINUA$' && got_cont=si
  local ok=1
  [ "$rc" = "$want" ] || ok=0
  echo "$out" | grep -qF "$text" || ok=0
  if [ "$want" = 0 ] && [ "$got_cont" != si ]; then ok=0; fi
  if [ "$want" != 0 ] && [ "$got_cont" = si ]; then ok=0; fi
  # Al abortar, el tarball no verificado debe borrarse; al continuar, debe quedar.
  if [ "$want" != 0 ] && [ -f "$WORK/tarball.tgz" ]; then ok=0; fi
  if [ "$want" = 0 ] && [ ! -f "$WORK/tarball.tgz" ]; then ok=0; fi
  if [ "$ok" = 1 ]; then echo "ok   $name (rc=$rc continua=$got_cont)"; else echo "FALLO $name rc=$rc (esperado $want) continua=$got_cont :: $out"; FAILS=$((FAILS+1)); fi
}
run_case sin_gh        0 0 0 "sin 'gh' no se pudo verificar" sin_gh
run_case gh_sin_sesion 4 1 0 "SIN sesion iniciada"
run_case sesion_falla  0 1 1 "no instalo"
run_case sesion_ok     0 0 0 "Atestacion de procedencia verificada"
echo "FALLOS: $FAILS"; exit $FAILS
