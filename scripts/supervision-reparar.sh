#!/usr/bin/env bash
# scripts/supervision-reparar.sh -- D4: supervision autorreparable e idempotente.
#
# Problema (OPORTUNIDADES-LOGS D4): tras un reemplazo de maquina la unidad
# systemd de usuario desaparece («sin-unidad») y el kernel queda parado hasta
# que alguien lo rearranca a mano. Este script es la reparacion en un comando:
# diagnostica en lenguaje llano, reinstala la unidad si falta o apunta a un
# binario que ya no existe, la habilita, la arranca y comprueba /health.
# Ejecutarlo dos veces seguidas no cambia nada la segunda (idempotente): solo
# escribe la unidad si su contenido difiere, y solo llama a systemctl para
# mutar cuando el estado no es el deseado.
#
# Uso:
#   bash scripts/supervision-reparar.sh            # diagnostica y repara
#   bash scripts/supervision-reparar.sh --check    # solo diagnostica (no toca nada)
#   bash scripts/supervision-reparar.sh --dry-run  # dice lo que haria, sin hacerlo
#
# Codigos de salida:
#   0  sano (o reparado y /health responde; degradado cuenta como vivo, se avisa)
#   3  --check/--dry-run: hay algo reparable pendiente
#   4  bloqueante no reparable aqui (sin systemd, sin binario): mensaje accionable
#   5  se intento arrancar y /health no respondio: mensaje con el siguiente paso
#
# Variables (operador y tests; en produccion no hace falta ninguna):
#   TYLLUAN_HOME        instalacion (defecto: ~/.tylluan)
#   TYLLUAN_BIN         binario tylluan-cli (defecto: $TYLLUAN_HOME/bin/tylluan-cli)
#   TYLLUAN_UNIT_DIR    carpeta de unidades de usuario (defecto: ~/.config/systemd/user)
#   TYLLUAN_SERVICE     nombre de la unidad (defecto: tylluan.service)
#   TYLLUAN_HEALTH_URL  defecto: http://127.0.0.1:47004/health
#   TYLLUAN_SYSTEMCTL   comando systemctl (defecto: systemctl)
#   TYLLUAN_LOGINCTL    comando loginctl (defecto: loginctl)
#   TYLLUAN_HEALTH_CMD  comando que recibe la URL y debe imprimir el cuerpo de
#                       /health (defecto: curl -fsS --max-time 3)
#   TYLLUAN_HEALTH_TRIES / TYLLUAN_HEALTH_DELAY  sondeos tras arrancar (defecto 15 x 2s)

set -u

MODE="repair"
case "${1:-}" in
    "") ;;
    --check) MODE="check" ;;
    --dry-run) MODE="dry-run" ;;
    -h|--help) sed -n '2,36p' "$0"; exit 0 ;;
    *) echo "opcion desconocida: $1 (usa --check, --dry-run o nada)" >&2; exit 2 ;;
esac

TYLLUAN_HOME="${TYLLUAN_HOME:-${HOME}/.tylluan}"
TYLLUAN_BIN="${TYLLUAN_BIN:-${TYLLUAN_HOME}/bin/tylluan-cli}"
UNIT_DIR="${TYLLUAN_UNIT_DIR:-${HOME}/.config/systemd/user}"
SERVICE="${TYLLUAN_SERVICE:-tylluan.service}"
UNIT_PATH="${UNIT_DIR}/${SERVICE}"
HEALTH_URL="${TYLLUAN_HEALTH_URL:-http://127.0.0.1:47004/health}"
SYSTEMCTL="${TYLLUAN_SYSTEMCTL:-systemctl}"
LOGINCTL="${TYLLUAN_LOGINCTL:-loginctl}"
HEALTH_TRIES="${TYLLUAN_HEALTH_TRIES:-15}"
HEALTH_DELAY="${TYLLUAN_HEALTH_DELAY:-2}"

PENDING=0   # hay algo reparable (para --check/--dry-run)
CHANGED=0   # se ha reparado algo en esta pasada

ok()    { printf '[ok]     %s\n' "$*"; }
falta() { printf '[falta]  %s\n' "$*"; PENDING=1; }
arreglo() { printf '[arreglo] %s\n' "$*"; CHANGED=1; }
aviso() { printf '[aviso]  %s\n' "$*"; }
error_llano() { printf '[error]  %s\n' "$*" >&2; }

# En --check/--dry-run ninguna accion mutante se ejecuta de verdad.
mutar() {
    if [ "$MODE" = "repair" ]; then
        "$@"
    else
        printf '         (en modo %s no se ejecuta: %s)\n' "$MODE" "$*"
        return 0
    fi
}

unidad_deseada() {
    cat <<EOF
[Unit]
Description=TylluanNexus kernel (instancia endurecida, solo loopback)
After=network.target

[Service]
Type=simple
WorkingDirectory=${TYLLUAN_HOME}
ExecStart=${TYLLUAN_BIN} start --headless
Restart=on-failure
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=full
ProtectHome=read-only
ReadWritePaths=${TYLLUAN_HOME}

[Install]
WantedBy=default.target
EOF
}

salud() {
    # Imprime el cuerpo de /health; rc!=0 si no responde.
    if [ -n "${TYLLUAN_HEALTH_CMD:-}" ]; then
        # shellcheck disable=SC2086
        ${TYLLUAN_HEALTH_CMD} "$HEALTH_URL" 2>/dev/null
    else
        curl -fsS --max-time 3 "$HEALTH_URL" 2>/dev/null
    fi
}

# ── 1. ¿Hay systemd de usuario? ──────────────────────────────────────────────
if ! command -v "$SYSTEMCTL" >/dev/null 2>&1; then
    error_llano "no encuentro systemctl: esta maquina no usa systemd (o no esta en el PATH)."
    error_llano "Sin systemd no puedo supervisar el arranque. Arranque manual: ${TYLLUAN_BIN} start --headless"
    error_llano "Alternativa sin systemd: una linea '@reboot ${TYLLUAN_BIN} start --headless' en 'crontab -e'."
    exit 4
fi
ok "systemctl presente"

# ── 2. ¿Existe el binario al que apuntaria la unidad? ────────────────────────
if [ ! -x "$TYLLUAN_BIN" ]; then
    error_llano "no existe el binario ${TYLLUAN_BIN}: la instalacion esta incompleta o se movio."
    error_llano "Reinstala Tylluan (install.sh) o ajusta TYLLUAN_HOME/TYLLUAN_BIN a la ruta real y repite."
    exit 4
fi
ok "binario presente: ${TYLLUAN_BIN}"

# ── 3. Unidad: ausente, rota (apunta a un binario que no existe) o sana ─────
# Una unidad existente cuyo ExecStart apunta a un binario real se respeta tal
# cual (puede ser personalizacion del operador); solo se regenera si falta o
# si apunta a algo que ya no existe -- el caso del reemplazo de maquina.
if [ ! -f "$UNIT_PATH" ]; then
    falta "no hay unidad ${SERVICE} en ${UNIT_DIR} (tipico tras reemplazar la maquina)"
    arreglo "instalo la unidad apuntando a ${TYLLUAN_BIN}"
    if [ "$MODE" = "repair" ]; then
        mkdir -p "$UNIT_DIR" || { error_llano "no puedo crear ${UNIT_DIR}"; exit 4; }
        unidad_deseada > "$UNIT_PATH" || { error_llano "no puedo escribir ${UNIT_PATH}"; exit 4; }
    fi
    mutar "$SYSTEMCTL" --user daemon-reload
else
    exec_actual=$(sed -n 's/^ExecStart=[-+@!]*\([^[:space:]]*\).*/\1/p' "$UNIT_PATH" | head -n 1)
    if [ -z "$exec_actual" ] || [ ! -x "$exec_actual" ]; then
        falta "la unidad ${SERVICE} apunta a '${exec_actual:-nada}', que no existe o no es ejecutable"
        arreglo "regenero la unidad apuntando a ${TYLLUAN_BIN} (copia previa en ${UNIT_PATH}.bak)"
        if [ "$MODE" = "repair" ]; then
            cp -p "$UNIT_PATH" "${UNIT_PATH}.bak" 2>/dev/null || true
            unidad_deseada > "$UNIT_PATH" || { error_llano "no puedo escribir ${UNIT_PATH}"; exit 4; }
        fi
        mutar "$SYSTEMCTL" --user daemon-reload
    else
        ok "unidad presente y apunta a un binario real (${exec_actual}); la respeto tal cual"
    fi
fi

# ── 4. Habilitada (arranca sola al iniciar sesion / con linger, sin sesion) ──
estado_enable=$("$SYSTEMCTL" --user is-enabled "$SERVICE" 2>/dev/null || true)
case "$estado_enable" in
    enabled|enabled-runtime|static)
        ok "unidad habilitada (${estado_enable}): arrancara sola"
        ;;
    masked)
        error_llano "la unidad ${SERVICE} esta enmascarada (masked): alguien la desactivo a proposito."
        error_llano "Si no fue a proposito: systemctl --user unmask ${SERVICE} y repite este script."
        exit 4
        ;;
    *)
        falta "la unidad no esta habilitada (estado: ${estado_enable:-desconocido}): no arrancaria sola"
        arreglo "la habilito (systemctl --user enable ${SERVICE})"
        mutar "$SYSTEMCTL" --user enable "$SERVICE" || {
            error_llano "systemctl no pudo habilitar ${SERVICE}. Revisa: systemctl --user status ${SERVICE}"
            exit 5
        }
        ;;
esac

# ── 5. Linger: sin el, el servicio de usuario muere al cerrar sesion ─────────
if command -v "$LOGINCTL" >/dev/null 2>&1; then
    linger=$("$LOGINCTL" show-user "${USER:-$(id -un)}" -p Linger --value 2>/dev/null || true)
    if [ "$linger" = "yes" ]; then
        ok "linger activo: Tylluan sigue vivo aunque cierres sesion"
    elif [ -n "$linger" ]; then
        falta "linger desactivado: al cerrar sesion, systemd pararia Tylluan"
        arreglo "intento activarlo (loginctl enable-linger)"
        if ! mutar "$LOGINCTL" enable-linger "${USER:-$(id -un)}" 2>/dev/null; then
            aviso "no pude activar linger (puede pedir permisos). Hazlo tu: loginctl enable-linger \"\$USER\""
        fi
    fi
fi

# ── 6. En marcha ahora mismo ─────────────────────────────────────────────────
estado_active=$("$SYSTEMCTL" --user is-active "$SERVICE" 2>/dev/null || true)
case "$estado_active" in
    active)
        ok "servicio en marcha"
        ;;
    failed)
        falta "el servicio esta en estado 'failed' (arranco y murio)"
        arreglo "limpio el fallo y lo rearranco (reset-failed + start)"
        mutar "$SYSTEMCTL" --user reset-failed "$SERVICE" || true
        mutar "$SYSTEMCTL" --user start "$SERVICE" || {
            error_llano "no arranca. Mira el motivo: journalctl --user -u ${SERVICE} -n 50"
            exit 5
        }
        ;;
    *)
        falta "el servicio no esta en marcha (estado: ${estado_active:-desconocido})"
        arreglo "lo arranco (systemctl --user start ${SERVICE})"
        mutar "$SYSTEMCTL" --user start "$SERVICE" || {
            error_llano "no arranca. Mira el motivo: journalctl --user -u ${SERVICE} -n 50"
            exit 5
        }
        ;;
esac

# ── 7. ¿Responde /health de verdad? ──────────────────────────────────────────
if [ "$MODE" != "repair" ]; then
    if [ "$PENDING" -eq 1 ]; then
        printf 'Diagnostico: hay reparaciones pendientes (modo %s, no se ha tocado nada).\n' "$MODE"
        printf 'Para aplicarlas: bash scripts/supervision-reparar.sh\n'
        exit 3
    fi
    cuerpo=$(salud || true)
    if [ -n "$cuerpo" ]; then
        ok "/health responde: ${cuerpo}"
        printf 'Diagnostico: supervision sana, nada que reparar.\n'
        exit 0
    fi
    falta "systemd dice que corre pero /health no responde en ${HEALTH_URL}"
    printf 'Diagnostico: algo no cuadra; mira journalctl --user -u %s -n 50\n' "$SERVICE"
    exit 3
fi

intento=1
cuerpo=""
while [ "$intento" -le "$HEALTH_TRIES" ]; do
    cuerpo=$(salud || true)
    [ -n "$cuerpo" ] && break
    sleep "$HEALTH_DELAY"
    intento=$((intento + 1))
done

if [ -z "$cuerpo" ]; then
    error_llano "el servicio arranco segun systemd pero /health no responde en ${HEALTH_URL} tras ${HEALTH_TRIES} intentos."
    error_llano "Siguiente paso: journalctl --user -u ${SERVICE} -n 50  (ahi dice por que no levanta)"
    exit 5
fi

case "$cuerpo" in
    *'"readiness":"ok"'*|*'"readiness": "ok"'*)
        ok "/health en verde (readiness ok)"
        ;;
    *'"readiness":"degraded"'*|*'"readiness": "degraded"'*)
        aviso "/health responde pero DEGRADADO: el kernel vive y algun guild always_on esta caido."
        aviso "Detalle: ${cuerpo}"
        aviso "Mira 'guilds_down' arriba y el motivo en /health?verbose=true (solo loopback)."
        ;;
    *'"readiness":"failed"'*|*'"readiness": "failed"'*)
        error_llano "/health responde con readiness=failed: el kernel vive pero sin guilds utiles."
        error_llano "Detalle: ${cuerpo}"
        error_llano "Siguiente paso: journalctl --user -u ${SERVICE} -n 50"
        exit 5
        ;;
    *)
        ok "/health responde: ${cuerpo}"
        ;;
esac

if [ "$CHANGED" -eq 1 ]; then
    printf 'Reparado: la supervision queda instalada, habilitada y en marcha.\n'
else
    printf 'Nada que reparar: la supervision ya estaba sana (idempotente).\n'
fi
exit 0
