# Contratos del kit comunidad

Regla común: kit ≠ acabado. Una pieza se cierra solo con la evidencia de
su fila, en hardware/VM real, registrada con versiones y salida de
comandos. Mientras tanto se etiqueta «kit» en todo parte.

## QEMU (GPL-2.0, proceso externo, nunca enlazado)

- Entrada: imagen que aporta el operador (`--image`), arquitectura
  `x86_64|aarch64`, RAM/vCPU con defaults modestos (2 GiB / 2).
- Script: `qemu/run-qemu.sh --dry-run` imprime el comando exacto sin
  ejecutar; sin `--dry-run` exige que `qemu-system-<arch>` exista y la
  imagen exista, y no descarga nada.
- Red: user-mode con reenvío solo de 47004 a loopback del anfitrión
  (`hostfwd=tcp:127.0.0.1:47004-:47004`). Interruptor del operador:
  `--no-net` quita la red; compartir carpeta es opt-in explícito
  (`--share DIR`, virtio-9p) porque es la puerta peligrosa.
- Evidencia de cierre: arranque + `/health` + recuerdo/recall tras
  reinicio de la VM, con versión de QEMU anotada. QEMU no es hardware:
  vale como VM declarada, nunca como Pi física.

## Lima (Apache-2.0)

- Plantilla `lima/tylluan.yaml`: VM Ubuntu, puerto 47004 reenviado,
  montaje de solo lectura por defecto. Interruptor: el operador edita
  `mounts` si quiere escritura, a sabiendas.
- Evidencia: `limactl start` + `/health` desde el anfitrión + RSS.

## Windows Sandbox (propietario, incluido en Windows Pro/Enterprise)

- Plantilla `windows-sandbox/tylluan.wsb`: carpeta compartida de solo
  lectura, red desactivada por defecto (`<Networking>Disable</Networking>`).
  Interruptor del operador: activar red o escritura editando el `.wsb`.
- Evidencia: instalador dentro del sandbox + `/health`, en Windows real.

## ESP32 compañero — ESP-IDF (Apache-2.0) y Embassy (MIT-OR-Apache-2.0)

- Contrato: el ESP32 es compañero de aprobación/presencia, no un kernel:
  firma desafíos con clave emparejada, botón físico aprueba planes
  pendientes, sin botón = denegado. Protocolo y simulación:
  `scripts/hardware-validation/esp32_validate.py`.
- ESP-IDF es la vía fiable (C3/S3/C6); Embassy/esp-hal es la vía a probar
  en C3/C6 por tamaño y Rust. Ninguna de las dos es firmware entregado en
  esta oleada: son contratos con criterio.
- Puerta peligrosa: flashear. Solo con comando explícito del operador y
  puerto serie nombrado; el kit nunca flashea solo.
- Evidencia: `esp32_validate.py --port ...` en placa real + aprobación
  con botón + replay rechazado (ver `scripts/hardware-validation/README.md`).

## Tauri companion (MIT-OR-Apache-2.0)

- Shell existente en `desktop/` (ventana nativa sobre el dashboard local).
- Contrato de claves: las claves raíz y tokens viven en Rust/llavero del
  SO, nunca en JS/WebView; el frontend solo habla con `127.0.0.1:47004`.
  Interruptor del operador: la app es opt-in; sin ella, dashboard web igual.
- Evidencia: build en Windows/Linux + SSE/reconexión + auth idéntica al
  navegador (pendiente declarado en `desktop/README.md`).
