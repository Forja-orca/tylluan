#!/usr/bin/env bash
# Prueba local (sin red) de validate_tar_members de install.sh (H-06):
# un tarball bueno pasa; ../, ruta absoluta, symlink y fichero fuera de la
# lista blanca se rechazan sin extraer nada.
set -u
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Extrae la funcion real de install.sh entre sus marcadores (no una copia).
sed -n '/# TAR-VALIDATION-BEGIN/,/# TAR-VALIDATION-END/p' "$REPO_ROOT/install.sh" > "$TMP/fn.sh"
# shellcheck disable=SC1091
. "$TMP/fn.sh"

fail=0
check() { # nombre, archivo, esperado(0 pasa / 1 rechaza)
  if validate_tar_members "$2" >/dev/null 2>"$TMP/err"; then rc=0; else rc=1; fi
  if [ "$rc" -eq "$3" ]; then
    echo "OK   $1 (rc=$rc)"
  else
    echo "FAIL $1 (rc=$rc, esperado $3): $(cat "$TMP/err")"
    fail=1
  fi
}

# Tarball bueno, con la forma que produce release.yml (tar czf sobre ".").
mkdir -p "$TMP/good/guilds" "$TMP/good/dashboard/dist"
printf 'bin' > "$TMP/good/tylluan-nexus"
printf 'bin' > "$TMP/good/tylluan-cli"
printf 'x' > "$TMP/good/checksums.txt"
printf 'x' > "$TMP/good/README.md"
printf 'x' > "$TMP/good/LICENSE"
printf 'x' > "$TMP/good/guilds/requirements.txt"
printf 'x' > "$TMP/good/dashboard/dist/index.html"
tar czf "$TMP/good.tar.gz" -C "$TMP/good" .
check "tarball de release valido" "$TMP/good.tar.gz" 0

# Hostil 1: traversal ../
mkdir -p "$TMP/evil1"
printf 'x' > "$TMP/evil1/tylluan-nexus"
tar czf "$TMP/evil1.tar.gz" -C "$TMP/evil1" --transform 's|tylluan-nexus|../escape|' tylluan-nexus 2>/dev/null \
  || tar czf "$TMP/evil1.tar.gz" -C "$TMP" evil1/../evil1/tylluan-nexus
check "miembro con ../" "$TMP/evil1.tar.gz" 1

# Hostil 2: ruta absoluta
tar czf "$TMP/evil2.tar.gz" -P "$TMP/good/tylluan-nexus" 2>/dev/null
check "miembro con ruta absoluta" "$TMP/evil2.tar.gz" 1

# Hostil 3: symlink que escapa
mkdir -p "$TMP/evil3/guilds"
printf 'bin' > "$TMP/evil3/tylluan-nexus"
ln -s /etc/passwd "$TMP/evil3/guilds/enlace"
tar czf "$TMP/evil3.tar.gz" -C "$TMP/evil3" .
check "symlink en el tarball" "$TMP/evil3.tar.gz" 1

# Hostil 4: fichero fuera de la lista blanca
mkdir -p "$TMP/evil4"
printf 'bin' > "$TMP/evil4/tylluan-nexus"
printf 'rm -rf /' > "$TMP/evil4/instalar-malware.sh"
tar czf "$TMP/evil4.tar.gz" -C "$TMP/evil4" .
check "fichero fuera de la lista blanca" "$TMP/evil4.tar.gz" 1

# Hostil 5: no es un tarball
printf 'esto no es un tar' > "$TMP/evil5.tar.gz"
check "fichero que no es tar.gz" "$TMP/evil5.tar.gz" 1

if [ "$fail" -eq 0 ]; then echo "test_install_tar_validation: TODO OK"; else echo "test_install_tar_validation: FALLOS"; fi
exit "$fail"
