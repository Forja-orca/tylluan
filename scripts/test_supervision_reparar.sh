#!/usr/bin/env bash
# scripts/test_supervision_reparar.sh -- D4: fixtures del reparador de supervision.
#
# Simula el reemplazo de maquina sin tocar el systemd real: systemctl y
# loginctl son stubs con estado en un mktemp, /health es un comando stub y la
# "instalacion" es una carpeta temporal con un binario falso ejecutable.
#
# Casos:
#   C1 sin unidad (maquina nueva) -> instala, habilita, arranca, health ok
#   C2 segunda pasada inmediata  -> idempotente: ninguna mutacion systemctl
#   C3 unidad rota (ExecStart a ruta muerta) -> regenera y deja .bak
#   C4 --check con unidad ausente -> rc 3 y no escribe ni muta nada
#   C5 sin binario                -> rc 4 accionable, no crea unidad
#   C6 health degradado           -> rc 0 pero avisa DEGRADADO con guilds_down
#   C7 health mudo tras arrancar  -> rc 5 con siguiente paso (journalctl)
#   C8 sin systemctl              -> rc 4 con alternativa manual/cron
set -u
REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
SCRIPT="${REPO_ROOT}/scripts/supervision-reparar.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/supervision.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

fails=0
check() { # nombre condicion(0/1 ya evaluada como rc de test)
    if [ "$2" -eq 0 ]; then printf 'ok   %s\n' "$1"; else printf 'FAIL %s\n' "$1"; fails=$((fails + 1)); fi
}

# ── Stubs ────────────────────────────────────────────────────────────────────
mkdir -p "$TMP/bin" "$TMP/state" "$TMP/home/.tylluan/bin" "$TMP/units"
printf '#!/bin/sh\nexit 0\n' > "$TMP/home/.tylluan/bin/tylluan-cli"
chmod +x "$TMP/home/.tylluan/bin/tylluan-cli"

cat > "$TMP/bin/systemctl" <<'STUB'
#!/usr/bin/env bash
# Stub systemctl --user con estado en $STUB_STATE; registra cada llamada.
echo "$*" >> "$STUB_STATE/calls.log"
[ "$1" = "--user" ] && shift
cmd="$1"; shift
case "$cmd" in
    is-enabled) cat "$STUB_STATE/enabled" 2>/dev/null || echo "disabled"; [ "$(cat "$STUB_STATE/enabled" 2>/dev/null)" = "enabled" ] ;;
    is-active)  cat "$STUB_STATE/active" 2>/dev/null || echo "inactive"; [ "$(cat "$STUB_STATE/active" 2>/dev/null)" = "active" ] ;;
    enable) echo enabled > "$STUB_STATE/enabled" ;;
    start)  echo active > "$STUB_STATE/active" ;;
    daemon-reload|reset-failed) ;;
    *) echo "stub systemctl: comando no simulado: $cmd" >&2; exit 1 ;;
esac
STUB
cat > "$TMP/bin/loginctl" <<'STUB'
#!/usr/bin/env bash
echo "$*" >> "$STUB_STATE/calls.log"
case "$1" in
    show-user) cat "$STUB_STATE/linger" 2>/dev/null || echo "no" ;;
    enable-linger) echo yes > "$STUB_STATE/linger" ;;
    *) exit 1 ;;
esac
STUB
cat > "$TMP/bin/health" <<'STUB'
#!/usr/bin/env bash
# Cuerpo en $STUB_STATE/health-body; si no existe, /health esta mudo.
[ -f "$STUB_STATE/health-body" ] || exit 7
cat "$STUB_STATE/health-body"
STUB
chmod +x "$TMP/bin/systemctl" "$TMP/bin/loginctl" "$TMP/bin/health"

run_script() { # args... ; salida en $OUT, rc en $RC
    OUT=$(env \
        HOME="$TMP/home" USER="operador" \
        TYLLUAN_HOME="$TMP/home/.tylluan" \
        TYLLUAN_UNIT_DIR="$TMP/units" \
        TYLLUAN_SYSTEMCTL="$TMP/bin/systemctl" \
        TYLLUAN_LOGINCTL="$TMP/bin/loginctl" \
        TYLLUAN_HEALTH_CMD="$TMP/bin/health" \
        TYLLUAN_HEALTH_TRIES=2 TYLLUAN_HEALTH_DELAY=0 \
        STUB_STATE="$TMP/state" \
        bash "$SCRIPT" "$@" 2>&1)
    RC=$?
}
reset_state() {
    rm -rf "$TMP/state" "$TMP/units"; mkdir -p "$TMP/state" "$TMP/units"
    echo '{"status":"ok","readiness":"ok","guilds_down":[]}' > "$TMP/state/health-body"
}

# C1: maquina nueva, sin unidad
reset_state
run_script
[ "$RC" -eq 0 ]; check C1_rc0 $?
[ -f "$TMP/units/tylluan.service" ]; check C1_unidad_instalada $?
grep -q "ExecStart=$TMP/home/.tylluan/bin/tylluan-cli start --headless" "$TMP/units/tylluan.service"; check C1_execstart_real $?
grep -q -- "--user enable tylluan.service" "$TMP/state/calls.log"; check C1_habilita $?
grep -q -- "--user start tylluan.service" "$TMP/state/calls.log"; check C1_arranca $?
grep -q "enable-linger" "$TMP/state/calls.log"; check C1_linger $?
printf '%s' "$OUT" | grep -q "Reparado"; check C1_mensaje $?

# C2: idempotencia -- segunda pasada sin mutaciones
: > "$TMP/state/calls.log"
run_script
[ "$RC" -eq 0 ]; check C2_rc0 $?
if grep -Eq "enable |start |daemon-reload|enable-linger" "$TMP/state/calls.log"; then m=1; else m=0; fi
[ "$m" -eq 0 ]; check C2_sin_mutaciones $?
printf '%s' "$OUT" | grep -q "idempotente"; check C2_mensaje $?

# C3: unidad rota tras reemplazo (apunta a ruta muerta)
reset_state
printf '[Service]\nExecStart=/ruta/muerta/tylluan-cli start --headless\n' > "$TMP/units/tylluan.service"
run_script
[ "$RC" -eq 0 ]; check C3_rc0 $?
grep -q "ExecStart=$TMP/home/.tylluan/bin/tylluan-cli" "$TMP/units/tylluan.service"; check C3_regenerada $?
[ -f "$TMP/units/tylluan.service.bak" ]; check C3_backup $?

# C4: --check no toca nada y avisa con rc 3
reset_state
run_script --check
[ "$RC" -eq 3 ]; check C4_rc3 $?
[ ! -f "$TMP/units/tylluan.service" ]; check C4_no_escribe $?
if grep -Eq "enable |start |daemon-reload" "$TMP/state/calls.log" 2>/dev/null; then m=1; else m=0; fi
[ "$m" -eq 0 ]; check C4_no_muta $?

# C5: sin binario -> bloqueante accionable, sin unidad fantasma
reset_state
OUT=$(env HOME="$TMP/home" USER="operador" TYLLUAN_HOME="$TMP/no-existe" \
    TYLLUAN_UNIT_DIR="$TMP/units" TYLLUAN_SYSTEMCTL="$TMP/bin/systemctl" \
    TYLLUAN_LOGINCTL="$TMP/bin/loginctl" TYLLUAN_HEALTH_CMD="$TMP/bin/health" \
    STUB_STATE="$TMP/state" bash "$SCRIPT" 2>&1); RC=$?
[ "$RC" -eq 4 ]; check C5_rc4 $?
[ ! -f "$TMP/units/tylluan.service" ]; check C5_sin_unidad $?
printf '%s' "$OUT" | grep -q "Reinstala"; check C5_accionable $?

# C6: health degradado -> vivo pero avisado
reset_state
echo '{"status":"ok","readiness":"degraded","guilds_down":["bash"]}' > "$TMP/state/health-body"
run_script
[ "$RC" -eq 0 ]; check C6_rc0 $?
printf '%s' "$OUT" | grep -q "DEGRADADO"; check C6_avisa $?
printf '%s' "$OUT" | grep -q "bash"; check C6_nombra_guild $?

# C7: health mudo tras arrancar -> rc 5 con siguiente paso
reset_state
rm -f "$TMP/state/health-body"
run_script
[ "$RC" -eq 5 ]; check C7_rc5 $?
printf '%s' "$OUT" | grep -q "journalctl"; check C7_siguiente_paso $?

# C8: sin systemctl -> rc 4 con alternativa
reset_state
OUT=$(env HOME="$TMP/home" USER="operador" TYLLUAN_HOME="$TMP/home/.tylluan" \
    TYLLUAN_UNIT_DIR="$TMP/units" TYLLUAN_SYSTEMCTL="$TMP/bin/no-systemctl" \
    STUB_STATE="$TMP/state" bash "$SCRIPT" 2>&1); RC=$?
[ "$RC" -eq 4 ]; check C8_rc4 $?
printf '%s' "$OUT" | grep -q "crontab"; check C8_alternativa $?

if [ "$fails" -eq 0 ]; then echo "supervision-reparar: todos los casos ok"; else echo "supervision-reparar: $fails FAIL"; exit 1; fi
