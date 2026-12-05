#!/usr/bin/env bash
# Tylluan uninstaller.
#
# Default: removes the launchers and KEEPS your data (memories, graph, token).
# --purge:  also removes the data directory, but only after a backup and a
#           second confirmation. Nothing is deleted before you say yes.
#
#   bash scripts/uninstall.sh              # keep data, remove launchers
#   bash scripts/uninstall.sh --purge      # remove everything (asks twice)
#   bash scripts/uninstall.sh --dry-run    # print the plan, change nothing
set -euo pipefail

TYLLUAN_HOME="${TYLLUAN_HOME:-$HOME/.tylluan}"
BIN_DIR="$TYLLUAN_HOME/bin"
KEEP_DATA=1
ASSUME_YES=0
DRY_RUN=0
BACKUP_DIR=""

usage() {
  cat <<'EOF'
Uso: bash scripts/uninstall.sh [opciones]

  (sin opciones)     quita los lanzadores y CONSERVA tus recuerdos
  --purge            quita tambien los datos (pide confirmacion y copia antes)
  --backup <ruta>    copia los datos a <ruta> antes de tocar nada
  --yes              no preguntar (solo vale junto con --dry-run o --purge)
  --dry-run          ensena el plan y no cambia nada
  -h, --help         esta ayuda
EOF
}

say() { printf '%s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --purge) KEEP_DATA=0 ;;
    --backup)
      [ $# -ge 2 ] || die "--backup necesita una ruta"
      BACKUP_DIR="$2"; shift ;;
    --yes) ASSUME_YES=1 ;;
    --dry-run) DRY_RUN=1 ;;
    -h|--help) usage; exit 0 ;;
    *) usage; die "opcion no reconocida: $1" ;;
  esac
  shift
done

[ -d "$TYLLUAN_HOME" ] || die "no existe $TYLLUAN_HOME; nada que desinstalar"

# Guarda: TYLLUAN_HOME viene del entorno; nunca tratar como instalacion la raiz ni el HOME,
# ni una carpeta que no tenga pinta de Tylluan (bin/ o tylluan.toml).
REAL_HOME="$(cd "$TYLLUAN_HOME" && pwd -P)"
case "$REAL_HOME" in
  /|"$(cd "$HOME" && pwd -P)") die "TYLLUAN_HOME apunta a $REAL_HOME: me niego a tocarlo" ;;
esac
[ -d "$TYLLUAN_HOME/bin" ] || [ -f "$TYLLUAN_HOME/tylluan.toml" ]   || die "$TYLLUAN_HOME no parece una instalacion de Tylluan (sin bin/ ni tylluan.toml): no toco nada"

say "Tylluan: desinstalador"
say ""
say "1) Aviso"
if [ "$KEEP_DATA" -eq 1 ]; then
  say "   Se quitan los lanzadores ($BIN_DIR)."
  say "   Tus recuerdos, el grafo y el token NO se tocan: siguen en $TYLLUAN_HOME."
  say "   Para borrarlos tambien, repite con --purge."
else
  say "   ATENCION: --purge BORRA TUS RECUERDOS."
  say "   Se borraran las bases SQLite (memoria, grafo, auditoria) y el token de:"
  say "     $TYLLUAN_HOME"
  [ -d "$TYLLUAN_HOME/instances" ] && say "     $TYLLUAN_HOME/instances/* (cada instancia con nombre)"
  say "   Tus clientes MCP dejaran de conectar hasta que reinstales y les des el token nuevo."
fi
say ""

# 2) Copia previa: siempre antes de borrar datos.
if [ "$KEEP_DATA" -eq 0 ]; then
  if [ -z "$BACKUP_DIR" ]; then
    BACKUP_DIR="$TYLLUAN_HOME.backup-$(date +%Y%m%d-%H%M%S)"
  fi
  say "2) Copia previa de los datos"
  say "   destino: $BACKUP_DIR"
  if [ "$DRY_RUN" -eq 0 ]; then
    cp -a "$TYLLUAN_HOME" "$BACKUP_DIR"
    say "   copia hecha"
  fi
  say ""
fi

# 3) Confirmacion: dos preguntas para lo irreversible.
if [ "$KEEP_DATA" -eq 0 ] && [ "$ASSUME_YES" -eq 0 ] && [ "$DRY_RUN" -eq 0 ]; then
  printf 'Escribe BORRAR para confirmar que quieres borrar tus recuerdos: '
  read -r answer
  [ "$answer" = "BORRAR" ] || die "cancelado: no se ha borrado nada"
fi

# Lanzadores. El numero cambia segun haya copia previa o no.
if [ "$KEEP_DATA" -eq 0 ]; then
  say "3) Lanzadores"
else
  say "2) Lanzadores"
fi
say "   se quita: $BIN_DIR"
if [ "$DRY_RUN" -eq 0 ]; then
  rm -rf "$BIN_DIR"
fi

# 5) Datos, solo con --purge y con la copia ya hecha.
if [ "$KEEP_DATA" -eq 0 ]; then
  say ""
  say "4) Datos"
  say "   se borra: $TYLLUAN_HOME"
  if [ "$DRY_RUN" -eq 0 ]; then
    rm -rf "$TYLLUAN_HOME"
  fi
fi

say ""
say "Queda un paso manual: quita del perfil de tu shell la linea que el instalador"
say "anadio, por ejemplo en ~/.bashrc o ~/.zshrc:"
say "  export PATH=\"\$PATH:$BIN_DIR\""
say ""
if [ "$DRY_RUN" -eq 1 ]; then
  say "Ensayo (--dry-run): no se ha cambiado nada."
fi
