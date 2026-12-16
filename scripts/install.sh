#!/usr/bin/env bash
# OBSOLETO (H-20): este era el instalador antiguo de desarrollo (sudo,
# /opt/tylluan-nexus, servicio systemd del sistema y descarga "simulada":
# podia habilitar un servicio sin binarios). No instala nada.
# La ruta actual, en el perfil del usuario y con verificacion de la release:
#   curl -fsSL https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.sh | bash
# (o el install.sh de la raiz de este repositorio). Windows: install.ps1.
echo "scripts/install.sh esta obsoleto y no instala nada." >&2
echo "Usa el instalador actual de la raiz del repositorio (install.sh), fijado a la release:" >&2
echo "  curl -fsSL https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.sh | bash" >&2
exit 1
