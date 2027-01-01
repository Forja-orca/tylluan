#!/usr/bin/env bash
set -euo pipefail

REPO="Forja-orca/tylluan"
TYLLUAN_HOME="${HOME}/.tylluan"
BIN_DIR="${TYLLUAN_HOME}/bin"
DATA_DIR="${TYLLUAN_HOME}"
CONFIG_FILE="${DATA_DIR}/config.toml"
# D192: registro de instancias con nombre (el mismo que lee `tylluan --instance`).
REGISTRY_FILE="${TYLLUAN_INSTANCES_FILE:-${TYLLUAN_HOME}/instances.toml}"

say() { printf "\033[1;32m%s\033[0m\n" "$*" >&2; }
info() { printf "\033[1;34m%s\033[0m\n" "$*" >&2; }
warn() { printf "\033[1;31m%s\033[0m\n" "$*" >&2; }
err() { printf "\033[1;31m%s\033[0m\n" "$*" >&2; exit 1; }

NO_START=0
SKIP_GUILD_DEPS=0
ALLOW_UNHASHED_DEPS=0
DOWNLOAD_PYTHON=0
INSTANCE="default"
UPGRADE=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-start) NO_START=1 ;;
    # P1 installer: skip creating ${TYLLUAN_HOME}/.venv and installing the Python
    # guild dependencies there (installed by default; the operator's system
    # Python is never touched).
    --skip-guild-deps) SKIP_GUILD_DEPS=1 ;;
    # P1 (TL T3907): installing guild deps WITHOUT the hash lock is opt-in.
    # Default is fail-closed: no requirements-hashes.txt means no pip run.
    --allow-unhashed-deps) ALLOW_UNHASHED_DEPS=1 ;;
    # U50 (T6608): descargar CPython portable si no hay Python valido (3.11-3.14).
    # Opt-in con flag explicito: la descarga solo con permiso (decision de Jose 1-dic).
    --download-python) DOWNLOAD_PYTHON=1 ;;
    # D192: instancia con nombre en vez de `default` (ver bloque de instancias).
    --instance) [ "$#" -ge 2 ] || err "--instance necesita un nombre"; INSTANCE="$2"; shift ;;
    --instance=*) INSTANCE="${1#--instance=}" ;;
    # D192: reinstalar encima de una instancia YA declarada es explicito.
    --upgrade) UPGRADE=1 ;;
    *) err "Unknown option: $1. Usage: install.sh [--no-start] [--skip-guild-deps] [--allow-unhashed-deps] [--download-python] [--instance <nombre>] [--upgrade]" ;;
  esac
  shift
done

ARCH=$(uname -m)
OS=$(uname -s | tr '[:upper:]' '[:lower:]')

# H-20: las releases solo construyen Windows x86_64 y Linux x86_64 (D221).
# macOS y ARM64 se rechazan aqui, con el motivo, en vez de intentar descargar
# un artefacto que la release ya no produce y fallar como si fuera la red.
case "$OS" in
  linux)
    case "$ARCH" in
      x86_64)        TARGET="x86_64-unknown-linux-gnu" ;;
      *)             err "Arquitectura Linux no soportada: $ARCH. Las releases de Tylluan solo publican Linux x86_64 (macOS y ARM64 se retiraron); compila desde el codigo: docs/getting-started/QUICKSTART.md" ;;
    esac
    ;;
  darwin)
    err "macOS no esta soportado por las releases actuales de Tylluan (solo Windows x86_64 y Linux x86_64, WSL incluido). Compila desde el codigo: docs/getting-started/QUICKSTART.md"
    ;;
  *) err "Sistema no soportado: $OS. Tylluan publica releases para Linux x86_64 (este instalador) y Windows x86_64 (install.ps1)." ;;
esac

info "Tylluan Installer"
info "Detected: ${OS} (${TARGET})"
say ""

ARCHIVE="tylluan-${TARGET}.tar.gz"

is_github_url() {
  # Compare the HOST only: a glob over the whole URL lets '*' cross a '/'
  # (https://evil.example/x.github.com/f would match) and leak GITHUB_TOKEN.
  case "$1" in https://*) ;; *) return 1 ;; esac
  _host="${1#https://}"
  _host="${_host%%/*}"
  case "$_host" in
    *@*|*:*) return 1 ;;
    github.com|*.github.com|*.githubusercontent.com) return 0 ;;
    *) return 1 ;;
  esac
}

curl_github() {
  # C-09 (D8): el token solo viaja si algun argumento es URL de GitHub;
  # curl ademas retira Authorization al redirigir a otro host.
  _send_token=0
  for _arg in "$@"; do
    if is_github_url "$_arg"; then _send_token=1; fi
  done
  if [ -n "${GITHUB_TOKEN:-}" ] && [ "$_send_token" = "1" ]; then
    curl -H "Authorization: Bearer ${GITHUB_TOKEN}" "$@"
  else
    curl "$@"
  fi
}

# -- Verificacion de la release ANTES de extraer (H-06) ----------------------
# El checksums.txt que viaja DENTRO del tarball solo detecta corrupcion: quien
# sustituya el tarball sustituye tambien sus sumas. La autenticidad viene del
# manifiesto EXTERNO que la release publica como asset aparte (checksums.txt
# con el SHA-256 de cada tarball, ver .github/workflows/release.yml) y de su
# atestacion de procedencia. Este instalador descarga ese manifiesto, verifica
# el tarball contra el y solo entonces valida miembros y extrae.
# Salidas explicitas (nunca silenciosas):
#   TYLLUAN_EXPECTED_SHA256=<hex>     huella esperada, sin descargar manifiesto
#   TYLLUAN_ALLOW_UNVERIFIED_ARCHIVE=1  instala sin verificacion externa (avisa)
sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    return 1
  fi
}

# TAR-VALIDATION-BEGIN
# validate_tar_members <archivo.tar.gz>
# Rechaza, sin extraer nada: rutas absolutas, componentes "..", barras
# invertidas, enlaces (symlink/hardlink), dispositivos/FIFO y cualquier
# miembro fuera de la lista blanca de la release. Devuelve 1 con el motivo
# en stderr. La lista blanca es lo que release.yml mete en el tarball:
# binarios, checksums.txt, README, LICENSE, guilds/ y dashboard/.
validate_tar_members() {
  _archive="$1"
  _listing="$(tar tzf "$_archive" 2>/dev/null)" || { echo "no es un tar.gz legible" >&2; return 1; }
  _verbose="$(tar tvzf "$_archive" 2>/dev/null)" || { echo "no se pudo listar el tarball" >&2; return 1; }
  # Tipos peligrosos: l=symlink h=hardlink c/b=dispositivo p=FIFO.
  if printf '%s\n' "$_verbose" | grep -Eq '^[lhcbp]'; then
    echo "el tarball contiene enlaces o dispositivos; rechazado" >&2
    return 1
  fi
  _bad="$(printf '%s\n' "$_listing" | awk '
    {
      name = $0
      sub(/^\.\//, "", name)
      if (name == "") next
      if (name ~ /^\//) { print "ruta absoluta: " $0; next }
      if (name ~ /\\/) { print "barra invertida: " $0; next }
      n = split(name, parts, "/")
      for (i = 1; i <= n; i++) {
        if (parts[i] == "..") { print "componente .. : " $0; next }
      }
      top = parts[1]
      if (top == "tylluan-nexus" || top == "tylluan-cli" || top == "checksums.txt" || top == "README.md" || top == "LICENSE" || top == "guilds" || top == "dashboard") next
      print "fuera de la lista blanca: " $0
    }')"
  if [ -n "$_bad" ]; then
    printf '%s\n' "$_bad" >&2
    return 1
  fi
  return 0
}
# TAR-VALIDATION-END

LATEST=""
if [ -n "${TYLLUAN_DOWNLOAD_URL:-}" ]; then
  URL="${TYLLUAN_DOWNLOAD_URL}"
  say "Using explicit download URL: ${URL}"
  say "Fetching Tylluan (${TARGET})..."
elif [ -n "${TYLLUAN_VERSION:-}" ]; then
  LATEST="${TYLLUAN_VERSION#v}"
  URL="https://github.com/${REPO}/releases/download/v${LATEST}/${ARCHIVE}"
  say "Using explicit version: v${LATEST} (${TARGET})..."
  say "Downloading Tylluan v${LATEST} (${TARGET})..."
else
  say "Detecting latest release..."
  # Resolve latest release tag without api.github.com to avoid anonymous API rate limits (T1128).
  # Following the HEAD redirect of /releases/latest yields Location: .../releases/tag/vX.Y.Z
  LATEST=$( (curl_github -sI "https://github.com/${REPO}/releases/latest" 2>/dev/null \
    | tr -d '\r' | grep -i '^location:' | head -1 | sed -E 's|.*/tag/v?||') || true )

  if [ -n "$LATEST" ]; then
    URL="https://github.com/${REPO}/releases/download/v${LATEST}/${ARCHIVE}"
    say "Downloading Tylluan v${LATEST} (${TARGET})..."
  else
    # Fallback to direct latest download redirect
    URL="https://github.com/${REPO}/releases/latest/download/${ARCHIVE}"
    say "Downloading Tylluan latest (${TARGET})..."
  fi
fi

mkdir -p "$BIN_DIR"
TMP_ARCHIVE=$(mktemp) || err "Failed to create temp file"
trap 'rm -f "$TMP_ARCHIVE"' EXIT
if [ -f "$URL" ]; then
  cp "$URL" "$TMP_ARCHIVE"
elif is_github_url "$URL"; then
  if ! curl_github -fsL "$URL" -o "$TMP_ARCHIVE"; then
    rm -f "$TMP_ARCHIVE"
    err "Download failed. Check your internet: $URL"
  fi
else
  if ! curl -fsL "$URL" -o "$TMP_ARCHIVE"; then
    rm -f "$TMP_ARCHIVE"
    err "Download failed. Check your internet: $URL"
  fi
fi
if ! tar tzf "$TMP_ARCHIVE" >/dev/null 2>&1; then
  rm -f "$TMP_ARCHIVE"
  err "Downloaded file is corrupted (not a valid archive). Try again."
fi

# H-06: verificar el tarball contra el manifiesto EXTERNO antes de extraer.
EXPECTED_SHA256="${TYLLUAN_EXPECTED_SHA256:-}"
if [ -z "$EXPECTED_SHA256" ] && [ "${TYLLUAN_ALLOW_UNVERIFIED_ARCHIVE:-}" != "1" ]; then
  case "$URL" in
    https://github.com/${REPO}/releases/download/*/${ARCHIVE}|https://github.com/${REPO}/releases/latest/download/${ARCHIVE})
      CHECKSUMS_URL="${URL%/${ARCHIVE}}/checksums.txt"
      TMP_MANIFEST=$(mktemp) || err "Failed to create temp file"
      if is_github_url "$CHECKSUMS_URL"; then
        curl_github -fsL "$CHECKSUMS_URL" -o "$TMP_MANIFEST" || { rm -f "$TMP_MANIFEST" "$TMP_ARCHIVE"; err "No pude descargar el manifiesto externo de sumas ($CHECKSUMS_URL); no instalo sin verificar. Si tu release es antigua y no lo publica, fija TYLLUAN_EXPECTED_SHA256 con la huella de la pagina de la release."; }
      else
        curl -fsL "$CHECKSUMS_URL" -o "$TMP_MANIFEST" || { rm -f "$TMP_MANIFEST" "$TMP_ARCHIVE"; err "No pude descargar el manifiesto externo de sumas ($CHECKSUMS_URL); no instalo sin verificar."; }
      fi
      EXPECTED_SHA256="$(awk -v a="$ARCHIVE" '$2 == a || $2 == "*" a {print $1}' "$TMP_MANIFEST" | head -1)"
      rm -f "$TMP_MANIFEST"
      if [ -z "$EXPECTED_SHA256" ]; then
        rm -f "$TMP_ARCHIVE"
        err "El manifiesto externo de la release no trae la huella de ${ARCHIVE}; no instalo sin verificar."
      fi
      ;;
    *)
      rm -f "$TMP_ARCHIVE"
      err "URL de descarga no estandar sin huella esperada: fija TYLLUAN_EXPECTED_SHA256=<sha256 del tarball> o, solo si sabes lo que haces, TYLLUAN_ALLOW_UNVERIFIED_ARCHIVE=1."
      ;;
  esac
fi
if [ -n "$EXPECTED_SHA256" ]; then
  ACTUAL_SHA256="$(sha256_of "$TMP_ARCHIVE")" || { rm -f "$TMP_ARCHIVE"; err "No hay sha256sum/shasum para verificar la release."; }
  if [ "$(printf '%s' "$ACTUAL_SHA256" | tr '[:upper:]' '[:lower:]')" != "$(printf '%s' "$EXPECTED_SHA256" | tr '[:upper:]' '[:lower:]')" ]; then
    rm -f "$TMP_ARCHIVE"
    err "SHA-256 del tarball no coincide con el manifiesto externo de la release; no instalo. Esperado: ${EXPECTED_SHA256} Obtenido: ${ACTUAL_SHA256}"
  fi
  say "SHA-256 del tarball verificado contra el manifiesto externo de la release."
else
  warn "AVISO: instalando SIN verificacion externa del tarball (TYLLUAN_ALLOW_UNVERIFIED_ARCHIVE=1)."
fi

# BEGIN verify_provenance_attestation (probada por tests/install_gh_attestation.sh)
# Tres casos, ninguno en silencio:
#   a) sin `gh`                      -> aviso, sigue solo con el SHA-256 externo.
#   b) `gh` SIN sesion iniciada      -> aviso fuerte, sigue con el SHA-256 externo.
#      (gh attestation verify exige sesion incluso en repos publicos y sale con
#      codigo 4; eso es un estado local de la maquina, no una prueba de ataque.)
#   c) `gh` CON sesion: si verify falla, ABORTA y muestra el motivo de gh.
verify_provenance_attestation() {
  _va_archive="$1"
  if ! command -v gh >/dev/null 2>&1; then
    warn "AVISO: sin 'gh' no se pudo verificar la atestacion de procedencia; solo el SHA-256 externo. Instala GitHub CLI para la verificacion completa."
    return 0
  fi
  if ! gh auth status >/dev/null 2>&1; then
    warn "AVISO: 'gh' esta instalado pero SIN sesion iniciada: no se verifica la atestacion de procedencia; solo el SHA-256 externo. Para la verificacion completa: gh auth login (o exporta GH_TOKEN) y repite."
    return 0
  fi
  _va_out=$(gh attestation verify "$_va_archive" -R "$REPO" 2>&1) || {
    rm -f "$_va_archive"
    warn "$_va_out"
    err "La atestacion de procedencia del tarball no verifica (gh attestation verify -R ${REPO}); no instalo."
  }
  say "Atestacion de procedencia verificada con gh."
}
# END verify_provenance_attestation

# C-09 (D8): atestacion de procedencia. El checksum externo detecta
# corrupcion/sustitucion parcial; la firma de procedencia (CI) detecta
# una cuenta comprometida. Con `gh` presente se verifica y un fallo
# aborta; sin `gh` se avisa en voz alta, nunca en silencio.
case "$URL" in
  https://github.com/${REPO}/releases/*)
    if [ "${TYLLUAN_ALLOW_UNVERIFIED_ARCHIVE:-}" != "1" ]; then
      verify_provenance_attestation "$TMP_ARCHIVE"
    fi
    ;;
esac

# H-06: validar miembros (rutas, enlaces, lista blanca) antes de extraer.
if ! validate_tar_members "$TMP_ARCHIVE"; then
  rm -f "$TMP_ARCHIVE"
  err "El tarball no paso la validacion de miembros; no se extrajo nada."
fi
TMP_STAGE=$(mktemp -d) || { rm -f "$TMP_ARCHIVE"; err "Failed to create staging directory"; }
if ! tar xzf "$TMP_ARCHIVE" -C "$TMP_STAGE" --strip-components=1 --no-same-owner --no-same-permissions; then
  rm -rf "$TMP_STAGE" "$TMP_ARCHIVE"
  err "Extraction failed"
fi
CHECKSUM_FILE="$TMP_STAGE/checksums.txt"
if [ ! -f "$CHECKSUM_FILE" ]; then
  rm -rf "$TMP_STAGE" "$TMP_ARCHIVE"
  err "Release archive has no checksums.txt; refusing to install unverified binaries."
fi
if command -v sha256sum >/dev/null 2>&1; then
  if ! (cd "$TMP_STAGE" && sha256sum -c checksums.txt); then
    rm -rf "$TMP_STAGE" "$TMP_ARCHIVE"
    err "SHA-256 verification failed; refusing to install."
  fi
elif command -v shasum >/dev/null 2>&1; then
  if ! (cd "$TMP_STAGE" && shasum -a 256 -c checksums.txt); then
    rm -rf "$TMP_STAGE" "$TMP_ARCHIVE"
    err "SHA-256 verification failed; refusing to install."
  fi
else
  rm -rf "$TMP_STAGE" "$TMP_ARCHIVE"
  err "No sha256sum/shasum available; cannot verify the release checksum."
fi
# H-06: copiar solo la lista blanca verificada, nunca "todo lo que traiga".
for _item in tylluan-nexus tylluan-cli checksums.txt README.md LICENSE guilds dashboard; do
  if [ -e "$TMP_STAGE/$_item" ]; then
    cp -R "$TMP_STAGE/$_item" "$BIN_DIR/"
  fi
done
if [ ! -f "$BIN_DIR/tylluan-nexus" ] || [ ! -f "$BIN_DIR/tylluan-cli" ]; then
  rm -rf "$TMP_STAGE"
  err "La release no trae los binarios tylluan-nexus/tylluan-cli; instalacion abortada."
fi
rm -rf "$TMP_STAGE"
rm -f "$TMP_ARCHIVE"
trap - EXIT

chmod +x "$BIN_DIR"/tylluan-nexus "$BIN_DIR"/tylluan-cli 2>/dev/null || true
# Backward compat: symlink tylluan-cli -> tylluan if only one exists
if [ ! -f "$BIN_DIR/tylluan" ] && [ -f "$BIN_DIR/tylluan-cli" ]; then
  ln -sf "$BIN_DIR/tylluan-cli" "$BIN_DIR/tylluan"
fi

if ! echo ":$PATH:" | grep -qF ":$BIN_DIR:"; then
  SHELL_PROFILE=""
  case "${SHELL:-}" in
    */zsh) SHELL_PROFILE="${ZDOTDIR:-$HOME}/.zshrc" ;;
    */bash) SHELL_PROFILE="$HOME/.bashrc" ;;
  esac
  if [ -n "$SHELL_PROFILE" ]; then
    # D192: mirar solo `$PATH` no basta. La sesión NO tiene la línea hasta que se
    # hace `source`, así que una segunda instalación la volvía a escribir: con
    # instancias, instalar N veces dejaba N `export PATH` idénticos en el perfil
    # (medido: D192_prueba_path_shell.log). Se mira también el perfil.
    if grep -qF "PATH=\"\$PATH:${BIN_DIR}\"" "$SHELL_PROFILE" 2>/dev/null; then
      info "PATH ya declarado en ${SHELL_PROFILE} — no lo repito."
    else
      echo "export PATH=\"\$PATH:${BIN_DIR}\"" >> "$SHELL_PROFILE"
      say "Added ${BIN_DIR} to PATH in ${SHELL_PROFILE}"
      say "   → Run: source ${SHELL_PROFILE}"
    fi
  else
    info "Add ${BIN_DIR} to your PATH manually, or run:"
    info "   export PATH=\"\$PATH:${BIN_DIR}\""
  fi
fi

say ""
# ── Instancias con nombre (D192) ───────────────────────────────────────
# `default` es la de siempre (~/.tylluan). Cualquier otro nombre vive en
# ~/.tylluan/instances/<nombre>, con su propio DATA_DIR y su propio puerto, y
# queda declarado en ${REGISTRY_FILE}. El registro se escribe en modo
# append-only: instalar una instancia NUNCA reescribe los bloques existentes, y
# en particular nunca toca el de `default` (ni sus datos ni su config).
#
# D194/T4437: el puerto por defecto NO se escribe aqui — se pregunta al CLI, que
# es el dueno del valor (crates/tylluan-cli/src/instances.rs, DEFAULT_PORT). Este
# script solo lo copia al registro y usa $PORT en todo lo demas (health, PID,
# `start`). Asi el numero vive en un solo sitio.
# `tail -n 1`: si el CLI escribe un aviso por stdout antes del numero, quedarse con
# TODO el flujo pegaba los digitos del aviso al puerto y salia un "puerto" de seis
# cifras (medido: el instalador lo escribia en el registro sin quejarse). Ademas se
# valida el rango, que es lo que corta ese caso.
CLI="${BIN_DIR}/tylluan"
# `|| true` dentro del grupo: con `set -o pipefail`, un CLI que no conoce el flag
# sale con rc=2 y, al ser una asignacion, tumbaba el instalador entero (medido:
# rc=2 sin ningun mensaje). El fallback existe justo para ese caso.
DEFAULT_PORT_RAW="$({ "$CLI" --print-default-port 2>/dev/null || true; } | tail -n 1)"
DEFAULT_INSTANCE_PORT="$(printf '%s' "$DEFAULT_PORT_RAW" | tr -dc '0-9')"

# D195 (1): el Install Smoke instala con el CLI **publicado**, que puede ser
# anterior a las instancias. Se le pregunta; si no sabe, se instala en modo
# clasico (default, sin registro nuevo y sin --port), que es lo que entiende.
if [ -n "$DEFAULT_INSTANCE_PORT" ] \
  && [ "$DEFAULT_INSTANCE_PORT" -ge 1 ] \
  && [ "$DEFAULT_INSTANCE_PORT" -le 65535 ]; then
  CLI_HAS_INSTANCES=1
else
  CLI_HAS_INSTANCES=0
  # FALLBACK (2): valor historico, SOLO para un CLI publicado anterior a D194
  # (v0.17.2 y anteriores), que no conoce `--print-default-port`. Con un CLI que
  # sabe contestar, este numero no se usa nunca.
  DEFAULT_INSTANCE_PORT=47004
fi

case "$INSTANCE" in
  *[!A-Za-z0-9_-]*|"") err "Nombre de instancia invalido: '${INSTANCE}' (usa letras, numeros, '-' o '_')" ;;
esac

# D195: con un CLI que no conoce instancias, pedir una con nombre es un error
# claro y temprano (no un `start --instance` que reventaria al final).
if [ "$CLI_HAS_INSTANCES" -eq 0 ] && [ "$INSTANCE" != "default" ]; then
  err "El binario instalado (${CLI}) no soporta instancias con nombre: no conoce '--instance'. Instala sin --instance, o usa un release posterior."
fi

mkdir -p "${TYLLUAN_HOME}"
touch "${REGISTRY_FILE}"

# Un TOML valido puede no acabar en salto de linea; sin esto el bloque nuevo se
# pegaria a la ultima linea del anterior.
ensure_trailing_newline() {
  if [ -s "$REGISTRY_FILE" ] && [ -n "$(tail -c 1 "$REGISTRY_FILE" 2>/dev/null || true)" ]; then
    printf '\n' >> "$REGISTRY_FILE"
  fi
}

instance_block() {
  awk -v name="$1" '
    $0 ~ "^\\[instances\\." name "\\]$" { f = 1; next }
    /^\[/ { f = 0 }
    f { print }
  ' "$REGISTRY_FILE"
}

instance_declared() { [ -n "$(instance_block "$1")" ]; }

instance_port() {
  instance_block "$1" \
    | sed -n 's/^[[:space:]]*port[[:space:]]*=[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
    | head -1
}

# Sin `[instances.default]`, un registro que solo declare otra instancia hace que
# `tylluan` (sin --instance) falle cerrado. Se deja SIEMPRE declarado.
if ! instance_declared default; then
  ensure_trailing_newline
  printf '\n[instances.default]\nport = %s\n' "$DEFAULT_INSTANCE_PORT" >> "$REGISTRY_FILE"
  info "Declarada [instances.default] port = ${DEFAULT_INSTANCE_PORT} en ${REGISTRY_FILE}"
fi

port_free() {
  if (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; then
    return 1
  fi
  return 0
}

next_free_port() {
  _p=47005
  while [ "$_p" -lt 47100 ]; do
    if ! grep -qE "^[[:space:]]*port[[:space:]]*=[[:space:]]*${_p}([[:space:]]|$)" "$REGISTRY_FILE" \
      && port_free "$_p"; then
      printf '%s\n' "$_p"
      return 0
    fi
    _p=$((_p + 1))
  done
  return 1
}

if [ "$INSTANCE" = "default" ]; then
  DATA_DIR="${TYLLUAN_HOME}"
  PORT="$(instance_port default)"
  PORT="${PORT:-$DEFAULT_INSTANCE_PORT}"
  info "Instancia: default (${DATA_DIR}, puerto ${PORT})"
else
  DATA_DIR="${TYLLUAN_HOME}/instances/${INSTANCE}"
  if instance_declared "$INSTANCE"; then
    if [ "$UPGRADE" -eq 0 ]; then
      err "La instancia '${INSTANCE}' ya existe en ${REGISTRY_FILE}. Reinstalar encima es explicito: repite con --upgrade."
    fi
    PORT="$(instance_port "$INSTANCE")"
    [ -n "$PORT" ] || err "La instancia '${INSTANCE}' esta declarada sin puerto en ${REGISTRY_FILE}."
    info "Instancia: ${INSTANCE} (--upgrade) -> ${DATA_DIR}, puerto ${PORT}"
  else
    if [ "$UPGRADE" -eq 1 ]; then
      err "No existe la instancia '${INSTANCE}': --upgrade solo reinstala una ya declarada."
    fi
    PORT="$(next_free_port)" || err "No hay puerto libre a partir de 47005."
    ensure_trailing_newline
    printf '\n[instances.%s]\nport = %s\ndata_dir = "%s"\n' \
      "$INSTANCE" "$PORT" "${DATA_DIR}/data" >> "$REGISTRY_FILE"
    say "Instancia '${INSTANCE}' declarada en ${REGISTRY_FILE} (puerto ${PORT})."
  fi
fi
say ""

# D195 (1): `--port` solo existe en CLIs nuevos y para `default` no hace falta
# (su puerto ya es el que escribe el config). Se pasa unicamente si hay instancia
# con nombre Y el CLI lo anuncia en `install --help`.
INSTALL_PORT_ARG=""
if [ "$INSTANCE" != "default" ]; then
  if "$CLI" install --help 2>&1 | grep -q -- '--port'; then
    INSTALL_PORT_ARG="--port ${PORT}"
  elif [ "$CLI_HAS_INSTANCES" -eq 1 ]; then
    err "Este binario no acepta 'install --port': no puedo fijar el puerto de la instancia '${INSTANCE}'."
  fi
fi

KERNEL_DATA_DIR="${TYLLUAN_DATA_DIR:-${DATA_DIR}/data}"
PID_FILE="${KERNEL_DATA_DIR}/tylluan-nexus.pid"
OLD_PID=""
if [ -f "$PID_FILE" ]; then
  # D195/R1 (Hermes): el PID file puede llevar una segunda linea `instance=…`;
# leerlo entero metia "PID\ninstance=x" en la comparacion y `kill -0` fallaba con
# el kernel vivo.
OLD_PID=$(head -1 "$PID_FILE" 2>/dev/null || true)
fi
# ── Python guilds (the 45 Python tool plugins) ─────────────────────────
# Policy: NEVER pip-install into the user's system Python from an installer
# (PEP 668 blocks it on Debian/Ubuntu/Fedora and it mutates the user's
# environment without consent). The operator's Python only *creates* a venv;
# the dependencies go into ${TYLLUAN_HOME}/.venv, which the kernel already
# prefers over the system interpreter (registry/guild_process.rs, find_python()).
#
# D192: es **una sola** .venv para todas las instancias, a propósito.
# `find_python()` busca `.venv` primero en la cadena del **ejecutable**
# (guild_process.rs:2391) y `~/.tylluan/.venv` es el segundo eslabón de
# `~/.tylluan/bin/tylluan-nexus`: si existiera, ganaría siempre a la de la
# instancia. Crear una .venv por instancia sería disco y tiempo tirados, y el
# `.venv` que usa el kernel sería otro (el del default) sin decirlo.
say "Python guilds (45 tools):"
# Solo la carpeta instalada: el directorio actual nunca aporta listas (R11).
GUILD_REQ="${BIN_DIR}/guilds"
VENV_DIR="${TYLLUAN_HOME}/.venv"
VENV_PY="${VENV_DIR}/bin/python"
REQ_HASHES="${GUILD_REQ}/requirements-hashes.txt"
REQ_PLAIN="${GUILD_REQ}/requirements.txt"

guild_deps_hint() {
  if [ -f "${REQ_HASHES}" ]; then
    info "  Install them later with:"
    info "    ${VENV_PY} -m pip install --require-hashes -r ${REQ_HASHES}"
  else
    warn "  SIN VERIFICACION DE HASHES: este release no trae requirements-hashes.txt."
    warn "  No hay un comando verificado que darte: vuelve a descargar el release"
    warn "  (deberia incluir guilds/requirements-hashes.txt) o revisa la cadena de suministro."
  fi
}

# U50 (T6608): CPython portable (python-build-standalone) cuando --download-python.
# Descarga SOLO con permiso: flag explicito (decision de Jose 1-dic; regla de flota
# "descargas solo con permiso"). Linux x86_64/aarch64. Verifica SHA256 contra el
# SHA256SUMS del propio release (TLS + mismo origen). TAG/version FIJADOS:
# actualizar a proposito tras verificar el release (aqui no hubo red para verificarlo).
download_python() {
  local PBS_TAG="20250604" PBS_VER="3.12.11" arch file url sums d pyhome
  case "$OS" in
    linux) case "$ARCH" in
             x86_64) arch="x86_64" ;;
             aarch64|arm64) arch="aarch64" ;;
             *) arch="" ;;
           esac ;;
    *) arch="" ;;
  esac
  if [ -z "$arch" ]; then
    warn "  --download-python: ${OS}/${ARCH} no soportado; se omite la descarga."
    return 1
  fi
  pyhome="${TYLLUAN_HOME}/python/${PBS_VER}-${arch}"
  if [ -x "${pyhome}/bin/python3" ]; then
    GUILD_PY="${pyhome}/bin/python3"
    say "  --download-python: reutilizando ${pyhome}/bin/python3 ($("$GUILD_PY" --version 2>&1))."
    return 0
  fi
  if ! command -v curl >/dev/null 2>&1; then
    warn "  --download-python: curl no encontrado; se omite la descarga."
    return 1
  fi
  file="cpython-${PBS_VER}+${PBS_TAG}-${arch}-unknown-linux-gnu-install_only.tar.gz"
  url="https://github.com/astral-sh/python-build-standalone/releases/download/${PBS_TAG}/${file}"
  sums="https://github.com/astral-sh/python-build-standalone/releases/download/${PBS_TAG}/SHA256SUMS"
  # U50-v2 (T6627): descargar a $d/$file (mktemp -d + el nombre que figura en
  # SHA256SUMS): sha256sum -c abre el fichero por nombre desde el cwd; con un
  # mktemp de otro nombre la verificacion nunca pasaba (TL lo reprodujo:
  # «FAILED open or read» -> --download-python abortaba siempre).
  d=$(mktemp -d) || { warn "  --download-python: mktemp fallo."; return 1; }
  say "  --download-python: descargando CPython portable ${PBS_VER} (${arch})..."
  if ! curl_github -fsL "$url" -o "$d/$file"; then
    warn "  --download-python: fallo la descarga: ${url}"
    warn "  (TAG ${PBS_TAG} fijado sin verificacion de red; si da 404, actualizar el TAG)"
    rm -rf "$d"
    return 1
  fi
  if ! ( cd "$d" && curl_github -fsL "$sums" 2>/dev/null | grep -F " ${file}" | sha256sum -c - >/dev/null 2>&1 ); then
    warn "  --download-python: verificacion SHA256 fallida para ${file}; no se usa."
    rm -rf "$d"
    return 1
  fi
  mkdir -p "$pyhome" || { warn "  --download-python: no puedo crear ${pyhome}."; rm -rf "$d"; return 1; }
  if ! tar -xzf "$d/$file" -C "$pyhome" --strip-components=1; then
    warn "  --download-python: fallo la extraccion."
    rm -rf "$d"
    return 1
  fi
  rm -rf "$d"
  if [ -x "${pyhome}/bin/python3" ]; then
    GUILD_PY="${pyhome}/bin/python3"
    say "  --download-python: CPython portable listo: $("$GUILD_PY" --version 2>&1)"
    return 0
  fi
  warn "  --download-python: ${pyhome}/bin/python3 no existe tras extraer."
  return 1
}

if [ "$SKIP_GUILD_DEPS" -eq 1 ]; then
  info "  Skipped (--skip-guild-deps)."
  guild_deps_hint
  # U-SMOKE (T6589): el operador pidio no instalar deps -> los guilds Python
  # quedaran abajo a posta; el gate U54 no debe fallar la instalacion por ello.
  U54_GUILD_DEPS_SKIPPED=1
elif [ -x "${VENV_PY}" ] && "${VENV_PY}" -c 'from mcp.server.fastmcp import FastMCP; import psutil' >/dev/null 2>&1; then
  # CAMINO 6.5: una instalacion vieja se pone al dia con las versiones fijadas
  # de este release. Si falla (sin red) se queda lo que habia.
  # Solo la lista del release instalado, nunca una carpeta del directorio actual.
  PINNED_HASHES="${BIN_DIR}/guilds/requirements-hashes.txt"
  if [ -f "${PINNED_HASHES}" ]; then
    "${VENV_PY}" -I -m pip install --require-hashes --only-binary=:all: --disable-pip-version-check --quiet --timeout 10 --retries 1 -r "${PINNED_HASHES}" \
      || warn "  AVISO: no se pudieron actualizar las dependencias; siguen las que habia."
  fi
  say "  guild deps OK in ${VENV_DIR}"
else
  GUILD_PY=""
  PY_TOOLD=""
  # U50 (T6608): sondea intérpretes versionados 3.14..3.11 antes que los genéricos.
  # Con varios Python en el sistema (p. ej. python3=3.10 y python3.12 presente) el
  # bucle viejo elegía el equivocado y saltaba los guilds. Rango soportado:
  # 3.11-3.14 (decisión de José 1-dic); >=3.15 se acepta con aviso de "sin probar".
  for c in python3.14 python3.13 python3.12 python3.11 python3 python; do
    if command -v "$c" >/dev/null 2>&1; then
      if "$c" -c 'import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)' >/dev/null 2>&1; then
        GUILD_PY="$c"
        break
      fi
      [ -n "$PY_TOOLD" ] || PY_TOOLD="$c"
    fi
  done
  if [ -n "$GUILD_PY" ] && ! "$GUILD_PY" -c 'import sys; sys.exit(0 if sys.version_info < (3, 15) else 1)' >/dev/null 2>&1; then
    warn "  $("$GUILD_PY" --version 2>&1) es mas reciente que el rango probado (3.11-3.14): se continua, sin probar."
  fi
  if [ -z "$GUILD_PY" ] && [ "$DOWNLOAD_PYTHON" -eq 1 ]; then
    # U50: no hay Python valido y el operador dio permiso (--download-python).
    # 3.5/U-AUD-EMPAQUETADO (TL T7429): un fallo de descarga NO puede acabar en
    # exito silencioso. El `|| true` viejo se lo tragaba, el flujo caia en
    # "Python 3.11+ not found" (engañoso: el operador pidio --download-python)
    # y marcaba U54_GUILD_DEPS_SKIPPED=1 => el gate U54 aceptaba => exit 0.
    if ! download_python; then
      err "download_python fallo (U50): CPython portable no descargado/extraido; instalacion abortada. Repite con --skip-guild-deps (kernel sin guilds) o instala Python 3.11+ a mano."
    fi
  fi
  if [ -n "$GUILD_PY" ] && ! "$GUILD_PY" -c 'import venv, ensurepip' >/dev/null 2>&1; then
    # U53: Debian/Ubuntu ship python3 without the venv module (python3-venv is a
    # separate package). `-m venv` failed and `|| true` hid it, so the guilds were
    # left down with a vague message. Say what is missing and the exact command.
    PYVER=$("$GUILD_PY" -c 'import sys; print("%d.%d" % sys.version_info[:2])' 2>/dev/null || true)
    info "  A $("$GUILD_PY" --version 2>&1) le falta el modulo venv/ensurepip: no puedo crear ${VENV_DIR}."
    if [ -n "$PYVER" ]; then
      info "  Instalalo y repite el instalador: sudo apt install python${PYVER}-venv"
    else
      info "  Instalalo y repite el instalador: sudo apt install python3-venv"
    fi
    guild_deps_hint
    U54_GUILD_DEPS_SKIPPED=1
  elif [ -z "$GUILD_PY" ] && [ -n "$PY_TOOLD" ]; then
    info "  $("$PY_TOOLD" --version 2>&1) found — guilds need Python 3.11+."
    info "  Upgrade: https://www.python.org/downloads/"
    info "  O repite con --download-python (CPython portable 3.12)."
    # U-SMOKE (T6589): Python < 3.11 (p. ej. ubuntu-22.04 trae 3.10) -> no se
    # crea .venv y los guilds quedaran abajo; el gate U54 acepta con aviso.
    U54_GUILD_DEPS_SKIPPED=1
  elif [ -z "$GUILD_PY" ]; then
    info "  Python 3.11+ not found — Python guilds won't run (kernel + MCP memory unaffected)."
    info "  Install Python 3.11+: https://www.python.org/downloads/"
    info "  O repite con --download-python (CPython portable 3.12)."
    [ -x "${VENV_PY}" ] && guild_deps_hint || true
    U54_GUILD_DEPS_SKIPPED=1
  else
    if [ ! -x "${VENV_PY}" ]; then
      info "  Creating ${VENV_DIR} with $("$GUILD_PY" --version 2>&1)..."
      # 3.5/U-AUD-EMPAQUETADO (TL T7429): error especifico del fallo concreto.
      # La deteccion de abajo sigue decidiendo; sin U54_GUILD_DEPS_SKIPPED el
      # gate U54 termina la instalacion con error (dependencia rota => no exit 0).
      if ! "$GUILD_PY" -m venv "${VENV_DIR}"; then
        info "  Error especifico: '${GUILD_PY} -m venv ${VENV_DIR}' ha fallado."
      fi
    fi
    if [ ! -x "${VENV_PY}" ]; then
      info "  Could not create ${VENV_DIR}."
      info "  Create it yourself with: ${GUILD_PY} -m venv ${VENV_DIR}"
      guild_deps_hint
    else
      info "  Installing guild dependencies into ${VENV_DIR} (one time, this can take a few minutes)..."
      # 3.5/U-AUD-EMPAQUETADO (TL T7429): capturar el rc de pip y decir que
      # fallo exactamente. El fallo deja de ser silencioso: mensaje especifico,
      # y la comprobacion de abajo + el gate U54 (sin U54_GUILD_DEPS_SKIPPED)
      # terminan la instalacion con error.
      PIP_RC=0
      if [ -f "${REQ_HASHES}" ]; then
        "${VENV_PY}" -m pip install --require-hashes --disable-pip-version-check -r "${REQ_HASHES}" || PIP_RC=$?
        if [ "$PIP_RC" -ne 0 ]; then
          info "  Error especifico: pip install --require-hashes ha fallado (rc=${PIP_RC})."
        fi
      elif [ "$ALLOW_UNHASHED_DEPS" -eq 1 ]; then
        warn "  AVISO: SIN VERIFICACION DE HASHES (el release no trae requirements-hashes.txt)."
        warn "  Sigues con --allow-unhashed-deps: se instalan rangos sin comprobar."
        "${VENV_PY}" -m pip install --disable-pip-version-check -r "${REQ_PLAIN}" || PIP_RC=$?
        if [ "$PIP_RC" -ne 0 ]; then
          info "  Error especifico: pip install (sin hashes) ha fallado (rc=${PIP_RC})."
        fi
      else
        warn "  SIN VERIFICACION DE HASHES: el release no trae requirements-hashes.txt."
        warn "  NO instalo dependencias Python sin hashes (falla cerrado)."
        warn "  Si aceptas el riesgo, repite con --allow-unhashed-deps."
      fi
      if "${VENV_PY}" -c 'from mcp.server.fastmcp import FastMCP; import psutil' >/dev/null 2>&1; then
        say "  guild deps OK in ${VENV_DIR}"
      else
        info "  Guild dependencies are NOT installed (pip did not finish)."
        guild_deps_hint
      fi
    fi
  fi
fi
say ""
# `install --profile portable` writes tylluan.toml AND boots the kernel
# itself (chdir's to the config dir first so the kernel finds it). If a
# config already exists it refuses without --force, so boot directly --
# from the config dir, otherwise the kernel would not discover the file.
if [ "$NO_START" -eq 1 ]; then
  if [ -f "${DATA_DIR}/tylluan.toml" ]; then
    say "Existing tylluan.toml found - keeping it. Kernel not started (--no-start)."
  else
    say "Installing portable profile (writes tylluan.toml, no start)..."
    # --dir: el CLI resolvia HOME (antes que nada) y podia escribir el
    # tylluan.toml en un home distinto del DATA_DIR de este instalador, dejando
    # huerfano el .venv que creamos aqui. Fijarlo mantiene todo junto.
    # --port (D192): el config generado tiene que declarar el puerto de ESTA
    # instancia; si no, el kernel arrancaria en el puerto de `default`.
    "${BIN_DIR}/tylluan" install --profile portable --no-start --dir "${DATA_DIR}" ${INSTALL_PORT_ARG}
  fi
else
  if [ -f "${DATA_DIR}/tylluan.toml" ]; then
    say "Existing tylluan.toml found - keeping it. Starting kernel..."
    if [ "$INSTANCE" = "default" ]; then
      (cd "${DATA_DIR}" && "${BIN_DIR}/tylluan" start) </dev/null >/dev/null 2>&1 &
    else
      (cd "${DATA_DIR}" && "${BIN_DIR}/tylluan" start --instance "${INSTANCE}") </dev/null >/dev/null 2>&1 &
    fi
  else
    say "Installing portable profile (writes tylluan.toml + starts kernel)..."
    if [ "$INSTANCE" = "default" ]; then
      "${BIN_DIR}/tylluan" install --profile portable --dir "${DATA_DIR}" ${INSTALL_PORT_ARG}
    else
      # En modo instancia el config se escribe sin arrancar y el arranque va por
      # `start --instance`: es el unico camino que le pasa al kernel su
      # TYLLUAN_DATA_DIR (si no, el kernel usaria ./data-port-<puerto>).
      "${BIN_DIR}/tylluan" install --profile portable --no-start --dir "${DATA_DIR}" ${INSTALL_PORT_ARG}
      (cd "${DATA_DIR}" && "${BIN_DIR}/tylluan" start --instance "${INSTANCE}") </dev/null >/dev/null 2>&1 &
    fi
  fi

# U54-GATE-BEGIN
# U54: decide el resultado de un sondeo de /health. Entrada (variables):
#   HEALTH_BODY, HEALTH_CODE, POLL, POLL_MAX. Salida por stdout:
#   "accept"        -> la instalacion puede terminar con exito
#   "wait"          -> seguir sondeando
#   "fail <motivo>" -> la instalacion debe terminar con error (exit 1)
# Regla U54: al llegar al ultimo sondeo, si una herramienta declarada
# (guild always_on, listada en guilds_down) no arranco, o readiness=failed,
# la instalacion FALLA en vez de solo avisar. Los kernels pre-D212 (sin
# campo readiness) siguen valiendo por el codigo HTTP 200, como antes.
u54_health_gate() {
  local body="$HEALTH_BODY" code="$HEALTH_CODE" poll="$POLL" max="$POLL_MAX"
  local readiness guilds_down
  readiness=$(printf '%s' "$body" | grep -o '"readiness":"[a-z]*"' | head -1 | cut -d'"' -f4 || true)
  # Compatibilidad pre-D212: sin `readiness` en el cuerpo, vale el 200.
  [ -z "$readiness" ] && [ "$code" = "200" ] && readiness="ok"
  guilds_down=$(printf '%s' "$body" | grep -o '"guilds_down":\[[^]]*\]' | head -1 | cut -d: -f2 || true)
  if [ -z "$readiness" ]; then
    if [ "$poll" -ge "$max" ]; then
      printf 'fail kernel did not answer /health with a readable readiness (code=%s)\n' "$code"
    else
      printf 'wait\n'
    fi
    return 0
  fi
  if [ "$readiness" = "ok" ]; then
    printf 'accept\n'
    return 0
  fi
  if [ "$poll" -ge "$max" ]; then
    if [ "$readiness" = "failed" ]; then
      printf 'fail kernel readiness=failed (code=%s)\n' "$code"
    elif [ -n "$guilds_down" ] && [ "$guilds_down" != "[]" ]; then
      # U-SMOKE (T6589): si el instalador NO instalo las deps Python a posta
      # (--skip-guild-deps, sin Python 3.11+, o sin modulo venv — p. ej.
      # ubuntu-22.04 con Python 3.10), los guilds siempre_on quedaran abajo
      # y eso NO es un fallo de instalacion: el kernel esta arriba y la
      # memoria funciona. Se acepta (el llamador ya avisa con readiness!=ok).
      # Sin la marca, guilds_down no vacio sigue siendo fail (contrato U54).
      if [ "${U54_GUILD_DEPS_SKIPPED:-0}" = "1" ]; then
        printf 'accept\n'
      else
        printf 'fail declared tools did not start (readiness=%s guilds_down=%s)\n' "$readiness" "${guilds_down:-[]}"
      fi
    else
      printf 'accept\n'
    fi
    return 0
  fi
  printf 'wait\n'
}
# U54-GATE-END
  say "Waiting for kernel to be ready..."
  KERNEL_PID=""
  for i in $(seq 1 30); do
    if [ -f "$PID_FILE" ]; then
      KERNEL_PID=$(head -1 "$PID_FILE" 2>/dev/null || true)  # D195/R1
      if [ -n "$KERNEL_PID" ] && kill -0 "$KERNEL_PID" 2>/dev/null; then
        break
      fi
    fi
    if [ "$i" -eq 30 ]; then
      err "Kernel did not write a live PID file at ${PID_FILE}. Check logs at ${DATA_DIR}/logs/"
    fi
    sleep 1
  done
  if [ -n "$OLD_PID" ] && [ "$KERNEL_PID" = "$OLD_PID" ]; then
    err "PID file still points to the previous kernel (PID ${OLD_PID}); refusing to report success."
  fi
  for i in $(seq 1 30); do
    # D212 (DEC-20261118-18): se lee `readiness` del cuerpo, no solo el código HTTP.
    # `/health` responde 200 siempre que el kernel está vivo; la salud real va en el cuerpo.
    # `ok` se acepta al instante; `degraded`/`failed` se esperan (los guilds pueden estar
    # arrancando) y, si siguen así al final, se AVISA y se termina: el kernel SÍ está
    # arriba (CI lo vio con 503 y el instalador colgaba con un kernel vivo).
    # D212e (Hermes T4673): nombre UNICO con `mktemp`. Antes el temporal llevaba el PID como
    # nombre predecible en un directorio compartido: el patron clasico de symlink/race.
    HEALTH_TMP=$(mktemp "${TMPDIR:-/tmp}/tylluan_health.XXXXXX" 2>/dev/null || true)
    if [ -n "$HEALTH_TMP" ]; then
      HEALTH_CODE=$(curl -s -o "$HEALTH_TMP" -w '%{http_code}' \
        "http://127.0.0.1:${PORT}/health" 2>/dev/null || true)
      HEALTH_BODY=$(cat "$HEALTH_TMP" 2>/dev/null || true)
      rm -f "$HEALTH_TMP"
    else
      # Sin `mktemp` no hay cuerpo: vale el codigo HTTP (igual que con las releases anteriores a
      # D212). Preferimos perder el `readiness` a escribir en un fichero de nombre predecible.
      HEALTH_CODE=$(curl -s -o /dev/null -w '%{http_code}' \
        "http://127.0.0.1:${PORT}/health" 2>/dev/null || true)
      HEALTH_BODY=""
    fi
    # `|| true`: este script corre con `set -euo pipefail`; un kernel publicado antes de D212
    # no emite `readiness`, `grep -o` no casa, el pipeline devuelve 1 y el instalador moria
    # EN SILENCIO con codigo 1 (Install Smoke, push 375 y 376).
    READINESS=$(printf '%s' "$HEALTH_BODY" | grep -o '"readiness":"[a-z]*"' | head -1 | cut -d'"' -f4 || true)
    # Compatibilidad: las releases anteriores a D212 no emiten `readiness`. Si no viene,
    # vale el 200 (que es lo que siempre significó "kernel arriba").
    [ -z "$READINESS" ] && [ "$HEALTH_CODE" = "200" ] && READINESS="ok"
    # U54: la decision (accept/wait/fail) vive en u54_health_gate, con marcadores,
    # para que el ensayo de instalacion ejecute ESTE codigo real y no una copia.
    POLL="$i"; POLL_MAX=30
    GATE=$(u54_health_gate)
    case "$GATE" in
      accept)
        if ! kill -0 "$KERNEL_PID" 2>/dev/null; then
          err "Port ${PORT} answers but PID ${KERNEL_PID} is not alive: another kernel is occupying it."
        fi
        if [ "$READINESS" != "ok" ]; then
          warn "Kernel is up but readiness=${READINESS} (always-on guilds down: $(printf '%s' "$HEALTH_BODY" | grep -o '"guilds_down":\[[^]]*\]' | head -1 | cut -d: -f2)). Memory and recall work; guild tools may not."
        fi
        say "Tylluan is running at http://127.0.0.1:${PORT} (PID ${KERNEL_PID}, readiness=${READINESS})"
        break
        ;;
      fail*)
        # U54: herramienta declarada caida al final del sondeo -> la instalacion falla.
        err "U54: ${GATE#fail } Check logs at ${DATA_DIR}/logs/"
        ;;
    esac
    if [ "$i" -eq 30 ]; then
      err "Kernel did not start within 30 seconds. Check logs at ${DATA_DIR}/logs/"
    fi
    printf "."
    sleep 1
  done
fi
say ""

say "Connect your MCP client:"
# El token esta en la raiz de la instancia (versiones publicadas y actualizaciones)
# o en data/ (instalacion nueva con nombre): se mira donde esta.
TOKEN_PATH_HINT="${DATA_DIR}/.tylluan-token"
if [ "${INSTANCE:-default}" != "default" ] && [ ! -f "$TOKEN_PATH_HINT" ]; then
  TOKEN_PATH_HINT="${DATA_DIR}/data/.tylluan-token"
fi
say ""
say "  Claude Code (run this in your terminal):"
echo "    claude mcp add --transport http tylluan http://127.0.0.1:${PORT}/mcp --header \"Authorization: Bearer \$(cat '${TOKEN_PATH_HINT}')\""
say ""
say "  Other MCP clients: add a Streamable HTTP server (not SSE) with"
echo "    URL:    http://127.0.0.1:${PORT}/mcp"
echo "    Header: Authorization: Bearer <contents of ${TOKEN_PATH_HINT}>"
say "  Keep that file private: anyone who has it can use your Tylluan."
say ""
say "  curl (verify):"
say "    curl http://127.0.0.1:${PORT}/health"
say ""
say "Getting started:"
say "  tylluan start    Start the Tylluan kernel"
say "  tylluan status   Check if kernel is running"
say "  tylluan doctor   Run diagnostic checks"
if [ "$INSTANCE" != "default" ]; then
  say "  tylluan stop --instance ${INSTANCE}    Stop the Tylluan kernel"
else
  say "  tylluan stop    Stop the Tylluan kernel (use --instance for named instances)"
fi

say ""
say "For better retrieval (BGE-M3):"
info "  tylluan download-models"
say ""


if [ -n "$LATEST" ]; then
  say "Tylluan v${LATEST} installed to ${BIN_DIR}/"
else
  say "Tylluan installed to ${BIN_DIR}/"
fi
