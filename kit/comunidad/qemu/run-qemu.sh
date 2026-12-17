#!/usr/bin/env bash
# QEMU (GPL-2.0) como proceso externo del operador - kit comunidad.
# Nunca se enlaza en Tylluan, nunca descarga imagenes: la imagen la aporta
# el operador. --dry-run imprime el comando exacto sin ejecutar nada.
set -euo pipefail

ARCH="x86_64"
IMAGE=""
RAM="2048"
CPUS="2"
DRY_RUN=0
NO_NET=0
SHARE=""

usage() {
  echo "Uso: run-qemu.sh --image IMG [--arch x86_64|aarch64] [--ram MB] [--cpus N]"
  echo "                 [--dry-run] [--no-net] [--share DIR]"
  echo "Red por defecto: user-mode, solo 127.0.0.1:47004 -> VM:47004."
  echo "--share comparte una carpeta con la VM (puerta peligrosa, opt-in)."
}

while [ $# -gt 0 ]; do
  case "$1" in
    --arch) ARCH="$2"; shift 2 ;;
    --image) IMAGE="$2"; shift 2 ;;
    --ram) RAM="$2"; shift 2 ;;
    --cpus) CPUS="$2"; shift 2 ;;
    --share) SHARE="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --no-net) NO_NET=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "opcion desconocida: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$ARCH" in
  x86_64|aarch64) ;;
  *) echo "arch no soportada: $ARCH (x86_64|aarch64)" >&2; exit 2 ;;
esac
if [ -z "$IMAGE" ]; then
  echo "falta --image: la imagen la aporta el operador, el kit no descarga nada" >&2
  exit 2
fi

QEMU="qemu-system-$ARCH"
CMD=("$QEMU" -m "$RAM" -smp "$CPUS" -drive "file=$IMAGE,format=raw,if=virtio" -nographic)
if [ "$ARCH" = "aarch64" ]; then
  CMD+=(-machine virt -cpu cortex-a72)
fi
if [ "$NO_NET" -eq 0 ]; then
  CMD+=(-netdev "user,id=net0,hostfwd=tcp:127.0.0.1:47004-:47004" -device virtio-net-pci,netdev=net0)
else
  CMD+=(-nic none)
fi
if [ -n "$SHARE" ]; then
  CMD+=(-virtfs "local,path=$SHARE,mount_tag=tylluan-share,security_model=mapped-xattr,readonly=on")
fi

printf 'Comando QEMU (externo GPL-2.0, VM declarada, no hardware):\n'
printf ' %q' "${CMD[@]}"
printf '\n'

if [ "$DRY_RUN" -eq 1 ]; then
  echo "dry-run: no se ha ejecutado nada."
  exit 0
fi
if ! command -v "$QEMU" >/dev/null 2>&1; then
  echo "$QEMU no esta instalado; instalarlo es decision del operador." >&2
  exit 1
fi
if [ ! -f "$IMAGE" ]; then
  echo "imagen no encontrada: $IMAGE" >&2
  exit 1
fi
exec "${CMD[@]}"
