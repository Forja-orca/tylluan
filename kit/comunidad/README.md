# Kit comunidad — QEMU/Lima/Sandbox, ESP32, Tauri (bloque 10)

**Esto es un kit, nunca un producto acabado.** Cada pieza dice qué está
probado sin hardware, qué falta en hardware/VM real, quién lo puede cerrar
y qué evidencia vale. Nada de aquí se enlaza en el núcleo de Tylluan ni
cambia el uso normal: son herramientas externas que el operador o la
comunidad ejecutan si quieren.

| Pieza | Licencia | Estado honesto |
|---|---|---|
| QEMU | GPL-2.0 (externo, nunca enlazado) | script dry-run + checklist; sin VM arrancada en esta oleada |
| Lima | Apache-2.0 | plantilla YAML validada por el checker; sin Lima instalado aquí |
| Windows Sandbox | propietario (Microsoft, del SO) | plantilla `.wsb`; solo Windows Pro/Enterprise, sin probar aquí |
| ESP-IDF | Apache-2.0 | contrato de compañero; protocolo simulado en `scripts/hardware-validation/` |
| Embassy / esp-hal | MIT-OR-Apache-2.0 | contrato alternativo a probar en C3/C6; sin firmware en esta oleada |
| Tauri companion | MIT-OR-Apache-2.0 | shell existente en `desktop/`; contrato de claves fuera de JS |

## Uso

```bash
python3 kit/comunidad/kit_check.py            # valida plantillas y dice qué herramientas hay
python3 kit/comunidad/kit_check.py --json     # lo mismo, máquina-legible
bash kit/comunidad/qemu/run-qemu.sh --dry-run --image tylluan-arm64.img --arch aarch64
```

`kit_check.py` no instala nada, no descarga nada y no arranca VM: informa.
Instalar QEMU/Lima/ESP-IDF/Tauri CLI es decisión del operador en su máquina.

## Interruptores del operador

Todo el kit es opt-in: sin ejecutar estos scripts no hay red nueva, ni VM,
ni firmware, ni app. Dentro de cada pieza, la fricción está solo en lo
irreversible o peligroso (flashear un ESP32, compartir una carpeta con una
VM, dar claves a una app), y cada contrato lo nombra con su interruptor.

Ver `CONTRATOS.md` (qué promete cada pieza y qué evidencia la cierra) y
`CHECKLIST.md` (corridas pendientes con dueño).
