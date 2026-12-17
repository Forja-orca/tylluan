# D8: sintaxis PowerShell verificable sin ejecutar los instaladores.
# Parsea cada .ps1 del repo con el parser real de PowerShell y falla
# si alguno no parsea. Uso: pwsh -File scripts/check_powershell_syntax.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$files = @(
    Get-ChildItem -Path $root -Filter '*.ps1'
    Get-ChildItem -Path (Join-Path $root 'scripts') -Recurse -Filter '*.ps1'
)
$failed = 0
foreach ($file in $files) {
    $tokens = $null
    $errors = $null
    [void][System.Management.Automation.Language.Parser]::ParseFile(
        $file.FullName, [ref]$tokens, [ref]$errors)
    if ($errors -and $errors.Count -gt 0) {
        $failed++
        Write-Host "FAIL $($file.FullName)"
        foreach ($e in $errors) {
            Write-Host "  line $($e.Extent.StartLineNumber): $($e.Message)"
        }
    } else {
        Write-Host "OK   $($file.FullName.Substring($root.Length + 1))"
    }
}
if ($failed -gt 0) {
    Write-Host "$failed fichero(s) PowerShell no parsean"
    exit 1
}
Write-Host "Todos los .ps1 parsean ($($files.Count) ficheros)"
