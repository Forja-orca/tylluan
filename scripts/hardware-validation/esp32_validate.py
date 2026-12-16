#!/usr/bin/env python3
"""Validacion del companero ESP32 (D8): protocolo simulado + serie real.

Sin hardware: simula el dispositivo (challenge-response HMAC-SHA256,
anti-replay por nonce de un solo uso, rechazo de firma manipulada) y
verifica el lado kernel del protocolo. Con --port /dev/ttyUSB0 habla
con el ESP32 fisico por serie (JSON por linea) y aplica los mismos
criterios. La simulacion NO afirma boot fisico: eso solo lo firma una
corrida con --port en hardware real (ver README.md).
"""
import argparse
import hashlib
import hmac
import json
import secrets
import sys


class SimulatedEsp32:
    """Dispositivo simulado: firma nonces con la clave emparejada."""

    def __init__(self, key: bytes):
        self._key = key
        self._seen_nonces: set[str] = set()

    def sign(self, nonce_hex: str) -> str:
        if nonce_hex in self._seen_nonces:
            raise ValueError("replay: nonce ya usado")
        self._seen_nonces.add(nonce_hex)
        return hmac.new(self._key, bytes.fromhex(nonce_hex), hashlib.sha256).hexdigest()


def verify(key: bytes, nonce_hex: str, signature_hex: str) -> bool:
    expected = hmac.new(key, bytes.fromhex(nonce_hex), hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, signature_hex)


def run_simulated() -> list[tuple[str, bool]]:
    key = secrets.token_bytes(32)
    device = SimulatedEsp32(key)
    results = []

    nonce = secrets.token_hex(16)
    sig = device.sign(nonce)
    results.append(("firma valida aceptada", verify(key, nonce, sig)))

    tampered = ("0" if sig[0] != "0" else "1") + sig[1:]
    results.append(("firma manipulada rechazada", not verify(key, nonce, tampered)))

    other_key = secrets.token_bytes(32)
    results.append(("clave ajena rechazada", not verify(other_key, nonce, sig)))

    try:
        device.sign(nonce)
        results.append(("replay de nonce rechazado", False))
    except ValueError:
        results.append(("replay de nonce rechazado", True))

    nonce2 = secrets.token_hex(16)
    results.append(("segundo nonce fresco aceptado",
                    verify(key, nonce2, device.sign(nonce2))))
    return results


def run_serial(port: str, key_hex: str) -> list[tuple[str, bool]]:
    """Hardware real: pide firma por serie y verifica. Requiere pyserial."""
    try:
        import serial  # type: ignore
    except ImportError:
        print("pyserial no instalado: pip install 'pyserial>=3.5,<4'", file=sys.stderr)
        raise SystemExit(2)
    key = bytes.fromhex(key_hex)
    results = []
    with serial.Serial(port, 115200, timeout=10) as ser:
        nonce = secrets.token_hex(16)
        ser.write((json.dumps({"op": "sign", "nonce": nonce}) + "\n").encode())
        line = ser.readline().decode().strip()
        resp = json.loads(line)
        results.append(("firma valida aceptada (serie)",
                        verify(key, nonce, resp.get("signature", ""))))
        # Replay: el mismo nonce no debe firmarse dos veces.
        ser.write((json.dumps({"op": "sign", "nonce": nonce}) + "\n").encode())
        line2 = ser.readline().decode().strip()
        resp2 = json.loads(line2) if line2 else {}
        results.append(("replay rechazado (serie)",
                        resp2.get("error") is not None
                        or not verify(key, nonce, resp2.get("signature", ""))))
    return results


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--port", help="puerto serie del ESP32 fisico (sin esto: simulado)")
    ap.add_argument("--key-hex", help="clave emparejada en hex (solo con --port)")
    args = ap.parse_args()
    if args.port:
        if not args.key_hex:
            ap.error("--port exige --key-hex")
        results = run_serial(args.port, args.key_hex)
        mode = f"FISICO {args.port}"
    else:
        results = run_simulated()
        mode = "SIMULADO (no afirma boot fisico)"
    print(f"ESP32 validacion [{mode}]")
    ok = True
    for name, passed in results:
        print(f"  {'PASS' if passed else 'FAIL'}  {name}")
        ok = ok and passed
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
