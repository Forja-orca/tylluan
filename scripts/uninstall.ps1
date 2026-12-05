# Tylluan uninstaller (Windows).
#
# Default: removes the launchers and KEEPS your data (memories, graph, token).
# -Purge:  also removes the data directory, but only after a backup and a
#          second confirmation.
#
#   powershell -File scripts/uninstall.ps1
#   powershell -File scripts/uninstall.ps1 -Purge
#   powershell -File scripts/uninstall.ps1 -DryRun
[CmdletBinding()]
param(
    [switch]$Purge,
    [switch]$Yes,
    [switch]$DryRun,
    [string]$Backup = ""
)

$ErrorActionPreference = "Stop"
$TylluanHome = if ($env:TYLLUAN_HOME) { $env:TYLLUAN_HOME } else { Join-Path $env:USERPROFILE ".tylluan" }
$BinDir = Join-Path $TylluanHome "bin"

function Say([string]$Text) { Write-Host $Text }

if (-not (Test-Path -LiteralPath $TylluanHome)) {
    Write-Error "No existe $TylluanHome; nada que desinstalar."
    exit 1
}

# Guarda: TYLLUAN_HOME viene del entorno; nunca tratar como instalacion la raiz de una unidad
# ni el perfil del usuario, ni una carpeta sin pinta de Tylluan (bin\ o tylluan.toml).
$RealHome = (Resolve-Path -LiteralPath $TylluanHome).ProviderPath.TrimEnd([char]92)
$Perfil = (Resolve-Path -LiteralPath $env:USERPROFILE).ProviderPath.TrimEnd([char]92)
if ($RealHome -eq $Perfil -or $RealHome -match '^[A-Za-z]:$') {
    Write-Error "TYLLUAN_HOME apunta a ${RealHome}: me niego a tocarlo."
    exit 1
}
if (-not (Test-Path -LiteralPath (Join-Path $TylluanHome "bin")) -and -not (Test-Path -LiteralPath (Join-Path $TylluanHome "tylluan.toml"))) {
    Write-Error "$TylluanHome no parece una instalacion de Tylluan (sin bin\ ni tylluan.toml): no toco nada."
    exit 1
}

Say "Tylluan: desinstalador"
Say ""
Say "1) Aviso"
if (-not $Purge) {
    Say "   Se quitan los lanzadores ($BinDir)."
    Say "   Tus recuerdos, el grafo y el token NO se tocan: siguen en $TylluanHome."
    Say "   Para borrarlos tambien, repite con -Purge."
} else {
    Say "   ATENCION: -Purge BORRA TUS RECUERDOS."
    Say "   Se borraran las bases SQLite (memoria, grafo, auditoria) y el token de:"
    Say "     $TylluanHome"
    $Instances = Join-Path $TylluanHome "instances"
    if (Test-Path -LiteralPath $Instances) { Say "     $Instances\* (cada instancia con nombre)" }
    Say "   Tus clientes MCP dejaran de conectar hasta que reinstales y les des el token nuevo."
}
Say ""

if ($Purge) {
    if (-not $Backup) {
        $Backup = "$TylluanHome.backup-$(Get-Date -Format 'yyyyMMdd-HHmmss')"
    }
    Say "2) Copia previa de los datos"
    Say "   destino: $Backup"
    if (-not $DryRun) {
        Copy-Item -LiteralPath $TylluanHome -Destination $Backup -Recurse
        Say "   copia hecha"
    }
    Say ""
}

if ($Purge -and -not $Yes -and -not $DryRun) {
    $Answer = Read-Host "Escribe BORRAR para confirmar que quieres borrar tus recuerdos"
    if ($Answer -ne "BORRAR") {
        Write-Error "Cancelado: no se ha borrado nada."
        exit 1
    }
}

Say $(if ($Purge) { "3) Lanzadores" } else { "2) Lanzadores" })
Say "   se quita: $BinDir"
if (-not $DryRun) {
    Remove-Item -LiteralPath $BinDir -Recurse -Force -ErrorAction SilentlyContinue
}

if ($Purge) {
    Say ""
    Say "4) Datos"
    Say "   se borra: $TylluanHome"
    if (-not $DryRun) {
        Remove-Item -LiteralPath $TylluanHome -Recurse -Force
    }
}

# PATH: the installer wrote it to the user environment, not to a profile file.
$UserPath = [Environment]::GetEnvironmentVariable("PATH", "User")
if ($UserPath -and $UserPath.Contains($BinDir)) {
    Say ""
    Say "Queda un paso manual: quita de tu PATH de usuario esta entrada:"
    Say "  $BinDir"
}

if ($DryRun) {
    Say ""
    Say "Ensayo (-DryRun): no se ha cambiado nada."
}
