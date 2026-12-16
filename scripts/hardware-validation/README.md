# Kit de validación de hardware — Pi/ARM64 y ESP32 (D8)

Estado honesto: el binario ARM64 del kernel se enlaza en esta máquina
(zig, glibc 2.31) y el protocolo ESP32 se verifica simulado. **No hay
Pi ni ESP32 físicos en esta máquina: nadie afirma boot físico.** Este
kit es lo que se ejecuta en el hardware real para cerrar esa parte, con
el criterio escrito antes de ejecutar.

## Criterio de aceptación (hardware real)

Pi (4/5, Raspberry Pi OS 64-bit):

1. `pi_validate.sh ./tylluan-nexus` en la Pi: arquitectura aarch64,
   ELF ARM aarch64, kernel arranca con datos desechables y `/health`
   responde en ≤30 s. RSS en reposo registrado (objetivo ≤50 MB
   perfil ligero, sin embeddings).
2. Recuerdo y recall de una frase en español tras reinicio del kernel
   (persistencia en la Pi, no solo arranque).
3. Supervivencia a corte de luz simulado (kill -9) sin corrupción:
   `/health` verde al rearrancar y el recuerdo sigue.

ESP32/S3 compañero:

1. `esp32_validate.py --port /dev/ttyUSB0 --key-hex <clave emparejada>`:
   firma válida aceptada, replay rechazado.
2. Aprobación física: un plan pendiente solo se aprueba con el botón
   del dispositivo; sin botón, denegado.

Si algo falla: se registra el log completo y el fallo es un hallazgo,
no se rebaja el criterio.

## Qué corre sin hardware (simulado, ya verificado)

```bash
python3 scripts/hardware-validation/esp32_validate.py
TYLLUAN_SIMULATE=1 bash scripts/hardware-validation/pi_validate.sh
pytest scripts/hardware-validation/test_kit.py
```

La simulación valida el protocolo y el propio kit. No sustituye la
corrida física: la resolución de D8 para hardware es «kit ejecutable +
criterio», y el boot físico queda como corrida pendiente de hardware,
declarada, no afirmada.
