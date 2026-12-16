#!/usr/bin/env bash
# Validacion Pi/ARM64 (D8). En la Pi fisica: comprueba arquitectura,
# binario ELF aarch64, arranque del kernel en loopback con datos
# desechables, /health y RSS. Con TYLLUAN_SIMULATE=1 ejecuta el mismo
# flujo contra un health simulado en cualquier maquina: valida el kit,
# NO afirma boot fisico (ver README.md, criterio de aceptacion).
set -euo pipefail

BIN="${1:-./tylluan-nexus}"
PORT="${TYLLUAN_VALIDATE_PORT:-47199}"
SIMULATE="${TYLLUAN_SIMULATE:-0}"
fail=0
check() { # nombre, resultado(0=ok)
    if [ "$2" -eq 0 ]; then echo "  PASS  $1"; else echo "  FAIL  $1"; fail=1; fi
}

if [ "$SIMULATE" = "1" ]; then
    echo "Pi validacion [SIMULADO: no afirma boot fisico]"
    # Health simulado: servidor minimo que responde como /health.
    python3 - "$PORT" <<'PY' &
import http.server, json, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"status": "ok", "simulated": True}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
PY
    SIM_PID=$!
    trap 'kill $SIM_PID 2>/dev/null || true' EXIT
    sleep 1
    curl -sf "http://127.0.0.1:${PORT}/health" | grep -q '"status": "ok"'
    check "health responde ok (simulado)" $?
    echo "  NOTA  arquitectura/binario/RSS solo se miden en Pi fisica"
    exit $fail
fi

echo "Pi validacion [FISICO $(uname -m)]"
[ "$(uname -m)" = "aarch64" ]
check "arquitectura aarch64" $?
[ -x "$BIN" ]
check "binario ejecutable: $BIN" $?
if command -v file >/dev/null 2>&1; then
    file "$BIN" | grep -q "ARM aarch64"
    check "ELF ARM aarch64" $?
fi
sha256sum "$BIN" || true

DATA_DIR="$(mktemp -d)"
trap 'kill ${KERNEL_PID:-} 2>/dev/null || true; rm -rf "$DATA_DIR"' EXIT
TYLLUAN_DATA_DIR="$DATA_DIR" "$BIN" --port "$PORT" >"$DATA_DIR/kernel.log" 2>&1 &
KERNEL_PID=$!
ok=1
for _ in $(seq 1 30); do
    if curl -sf "http://127.0.0.1:${PORT}/health" >/dev/null 2>&1; then ok=0; break; fi
    sleep 1
done
check "kernel arranca y /health responde en <=30s" $ok
if [ -r "/proc/$KERNEL_PID/status" ]; then
    grep VmRSS "/proc/$KERNEL_PID/status" || true
fi
exit $fail
