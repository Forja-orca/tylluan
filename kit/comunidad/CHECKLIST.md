# Checklist del kit comunidad — corridas pendientes

Cada fila: dueño sugerido + evidencia que la cierra. Sin evidencia, la
pieza sigue siendo kit (nunca «acabado»).

- [ ] QEMU aarch64: imagen ARM64 + `/health` + persistencia tras reinicio
      de VM. Dueño: comunidad con QEMU. Evidencia: comando, versión, salida.
- [ ] QEMU x86_64: instalador Linux en VM limpia. Dueño: comunidad.
- [ ] Lima (macOS/Linux): `limactl start lima/tylluan.yaml` + `/health`.
      Dueño: quien tenga Lima.
- [ ] Windows Sandbox: instalador + `/health` en Windows Pro/Enterprise.
      Dueño: quien tenga Windows con Sandbox.
- [ ] ESP32 ESP-IDF: placa real, firma válida, replay rechazado, botón
      aprueba / sin botón deniega. Dueño: quien tenga placa C3/S3/C6.
- [ ] ESP32 Embassy: mismo contrato en C3/C6 y comparación de tamaño/RAM
      contra ESP-IDF. Dueño: comunidad Rust embebido.
- [ ] Tauri: build Windows + Linux, SSE/reconexión y auth como navegador.
      Dueño: quien compile `desktop/`.
- [ ] Pi física: sigue en `scripts/hardware-validation/README.md` (D8);
      QEMU no la sustituye.
