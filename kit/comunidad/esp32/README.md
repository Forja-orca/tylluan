# ESP32 compañero — contrato kit (ESP-IDF / Embassy)

Licencias: **ESP-IDF Apache-2.0**, **Embassy/esp-hal MIT-OR-Apache-2.0**.
Kit, no firmware entregado.

Contrato: compañero de aprobación/presencia (firma desafíos con clave
emparejada, botón físico aprueba, sin botón deniega, replay rechazado).
Protocolo y simulación sin hardware:
`scripts/hardware-validation/esp32_validate.py` y su README (criterio D8).

- Vía fiable: ESP-IDF en C3/S3/C6.
- Vía a probar: Embassy/esp-hal en C3/C6 (Rust, tamaño/RAM por medir).
- Puerta peligrosa: flashear. Solo comando explícito del operador con
  puerto serie nombrado; este kit nunca flashea solo ni descarga toolchains.
- Cierre: placa real + `esp32_validate.py --port ...` + botón, con
  versiones anotadas en `../CHECKLIST.md`.
