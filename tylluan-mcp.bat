@echo off
REM Tylluan - Start kernel
REM Usage: .\tylluan-mcp.bat

cd /d "%~dp0"

rem Bootstrap: crear venv y sincronizar deps en primer arranque
if not exist "%~dp0.venv\Scripts\python.exe" (
    echo [Tylluan] Primera ejecucion: creando entorno virtual Python...
    python -m venv "%~dp0.venv"
)
if not exist "%~dp0.venv\Scripts\python.exe" goto :venv_failed
goto :venv_ok
:venv_failed
echo [Tylluan] ERROR: python no encontrado en PATH. Instala Python 3.12+
pause
exit /b 1
:venv_ok

echo [Tylluan] Sincronizando dependencias Python...
"%~dp0.venv\Scripts\pip" install -e . --quiet --no-warn-script-location --disable-pip-version-check
if errorlevel 1 goto :pip_failed
goto :pip_ok
:pip_failed
echo [Tylluan] ERROR: fallo la instalacion de dependencias
pause
exit /b 1
:pip_ok

REM Copy config if needed
if not exist "tylluan.toml" if exist "tylluan.example.toml" (
    echo No tylluan.toml found - copying from tylluan.example.toml
    copy tylluan.example.toml tylluan.toml
)

REM ---- Kernel staleness check: rebuild if any crates/ source or Cargo.toml/.lock
REM      is newer than the release binary, not only if the binary is missing.
set "REBUILD_KERNEL=0"
if not exist "target\release\tylluan-nexus.exe" set "REBUILD_KERNEL=1"
if "%REBUILD_KERNEL%"=="0" (
    for /f %%i in ('powershell -NoProfile -Command "$exe=(Get-Item 'target\release\tylluan-nexus.exe').LastWriteTime; $src=(Get-ChildItem -Path 'crates','Cargo.toml','Cargo.lock' -Recurse -Include *.rs,*.toml,Cargo.lock -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1).LastWriteTime; if($src -gt $exe){'1'}else{'0'}"') do set "REBUILD_KERNEL=%%i"
)
if "%REBUILD_KERNEL%"=="1" (
    echo [Tylluan] Codigo del kernel cambiado o binario ausente - compilando release...
    rem Oleada3-C: como la release oficial, con SQLCipher. En Windows el
    rem OpenSSL vendored necesita nasm: si falta, se dice en llano y no se
    rem compila en claro en silencio.
    where nasm >nul 2>nul
    if errorlevel 1 (
        echo [Tylluan] ERROR: falta nasm, necesario para compilar el cifrado SQLCipher en Windows.
        echo [Tylluan] Instala nasm ^(choco install nasm -y, o https://www.nasm.us^) y repite.
        echo [Tylluan] Alternativa consciente: cargo build --release -p tylluan-kernel sin cifrado
        echo [Tylluan] y [security] encrypt_at_rest = false en tylluan.toml ^(bases en claro^).
        pause
        exit /b 1
    )
    cargo build --release -p tylluan-kernel --features encryption
)
REM BEGIN U-BAT-UICORE
REM ---- UI-core staleness check: the dashboard build needs
REM      @tylluan/ui-core/dist (dashboard/package.json uses file:...). Same
REM      pattern as the kernel above; ci.yml:189-191 builds it before the
REM      dashboard. Without it the dashboard build fails (TS2305, exit 2).
set "UICORE_PRESENT=0"
if exist "packages\\tylluan-ui-core\\package.json" set "UICORE_PRESENT=1"
set "REBUILD_UICORE=0"
if "%UICORE_PRESENT%"=="1" if not exist "packages\\tylluan-ui-core\\dist\\index.js" set "REBUILD_UICORE=1"
if "%UICORE_PRESENT%"=="1" if "%REBUILD_UICORE%"=="0" if exist "packages\\tylluan-ui-core\\dist\\index.js" (
    for /f %%i in ('powershell -NoProfile -Command "$out=(Get-Item 'packages\\tylluan-ui-core\\dist\\index.js').LastWriteTime; $src=(Get-ChildItem -Path 'packages\\tylluan-ui-core\\src','packages\\tylluan-ui-core\\package.json' -Recurse -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1).LastWriteTime; if($src -gt $out){'1'}else{'0'}"') do set "REBUILD_UICORE=%%i"
)
if "%REBUILD_UICORE%"=="1" (
    echo [Tylluan] @tylluan/ui-core ausente o desactualizado - compilando, lo necesita el dashboard...
    pushd packages\\tylluan-ui-core
    call npm ci --ignore-scripts
    if errorlevel 1 (
        echo [Tylluan] ERROR: npm ci de @tylluan/ui-core fallo - no arranco el kernel.
        popd
        exit /b 1
    )
    call npm run build
    if errorlevel 1 (
        echo [Tylluan] ERROR: build de @tylluan/ui-core fallo - no arranco el kernel.
        popd
        exit /b 1
    )
    popd
)
REM END U-BAT-UICORE


REM ---- Dashboard staleness check: same pattern as the kernel above, flat
REM      (no nested if-blocks -- those are fragile under cmd.exe).
set "DASH_PRESENT=0"
if exist "dashboard\package.json" set "DASH_PRESENT=1"
set "REBUILD_DASH=0"
if "%DASH_PRESENT%"=="1" if not exist "dashboard\dist\index.html" set "REBUILD_DASH=1"
if "%DASH_PRESENT%"=="1" if "%REBUILD_DASH%"=="0" if exist "dashboard\dist\index.html" (
    for /f %%i in ('powershell -NoProfile -Command "$out=(Get-Item 'dashboard\dist\index.html').LastWriteTime; $src=(Get-ChildItem -Path 'dashboard\src','dashboard\package.json' -Recurse -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1).LastWriteTime; if($src -gt $out){'1'}else{'0'}"') do set "REBUILD_DASH=%%i"
)
if "%REBUILD_DASH%"=="1" (
    echo [Tylluan] Codigo del dashboard cambiado o build ausente - compilando...
    pushd dashboard
    call pnpm install
    call pnpm run build
    popd
)

REM Start kernel (foreground)
echo ======================================================================
echo  TYLLUAN NEXUS KERNEL IS STARTING (M40-P8 Zero-Config Invisible Onboarding)
echo  ----------------------------------------------------------------------
echo  Server Address:    http://127.0.0.1:47004 (SSE: /sse)
echo  Claude Code Quick: /mcp add tylluan sse http://127.0.0.1:47004/sse
echo  Codex Quick:       npx -y mcp-remote http://127.0.0.1:47004/sse
echo  Health Check:      curl http://127.0.0.1:47004/health
echo ======================================================================
pushd crates\tylluan-kernel
..\..\target\release\tylluan-nexus.exe
popd
