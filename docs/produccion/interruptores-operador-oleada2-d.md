# Interruptores del operador — oleada 2 equipo D (bloques 7, 9, 10)

Regla de Jose: Tylluan no es una jaula. Cada configuración es decisión del
operador, en lenguaje llano, con interruptor claro. La puerta dura va solo
en efectos peligrosos o irreversibles; el uso normal no se bloquea.

## Uso de la computadora: lo decide el operador

Que el agente toque la computadora (ejecutar comandos, tocar ficheros,
abrir red, usar una VM o una placa) es un permiso del operador, no un
derecho del agente ni una prohibición por defecto de Tylluan:

| Qué puede tocar | Interruptor (config) | Defecto | Cuándo / límites | Puerta dura |
|---|---|---|---|---|
| Ejecutar código en guilds (bash/code) | `[security.sandbox] enabled` + `profile = strict\|balanced\|permissive` | sandbox `enabled = false`, perfil `balanced` si se enciende | el operador elige perfil y overrides por guild (`tylluan-cli sandbox ...`) | dentro del permiso, lo irreversible (borrar, formatear, enviar fuera) sigue pidiendo puerta dura |
| Dispatch peligroso entre hogares (bash/filesystem/code por círculo Nebula) | `allow_dangerous_dispatch` en el círculo + lista `guild.tool` del par | `false` | solo si el operador lo enciende y la herramienta está en su lista exacta | sí: sin el interruptor, deniega aunque haya túnel y lista |
| Carpeta compartida con VM QEMU | `--share DIR` en `kit/comunidad/qemu/run-qemu.sh` | sin compartir | solo la carpeta nombrada, solo lectura | compartir es opt-in explícito; escribir en el anfitrión no se ofrece |
| Red de la VM QEMU | `--no-net` | red user-mode solo `127.0.0.1:47004` | el operador puede quitarla entera | ningún puerto del anfitrión se expone a la LAN |
| Carpeta/red en Windows Sandbox | `<ReadOnly>` y `<Networking>` en el `.wsb` | solo lectura, red desactivada | el operador edita la plantilla si quiere más | — |
| Montajes en Lima | `mounts[].writable` en `kit/comunidad/lima/tylluan.yaml` | `false` | escritura solo si el operador lo cambia | — |
| Flashear ESP32 | comando explícito con puerto serie nombrado | nunca automático | solo cuando el operador lo ordena en su placa | sí: el kit nunca flashea solo |
| App Tauri companion | instalar/abrir la app | opt-in; sin app, dashboard web igual | claves en Rust/llavero, nunca en JS | la app no recibe claves raíz en el WebView |

## Resto de puertas de estos bloques

| Puerta | Config | Defecto | Cómo cambiarlo | Efecto |
|---|---|---|---|---|
| Juez llama.cpp (modelo) | `[security.write_gate_judge] model_path` | apagado | ruta a tu `.gguf` | veredicto de modelo; sin él no arranca nada |
| Juez determinista local | `[security] deterministic_judge_fallback` | `true` | `false` en `tylluan.toml` | sin modelo y en `false`, la capa 2 no responde (solo capa 1); el texto normal pasa igual |
| Centinela | `[security.sentinel] mode` | `off` | `observe`/`enforce` + modelo | opt-in, fail-open si falla |
| Círculo Nebula | `enabled` en el JSON del círculo | `false` | `true` cuando quieras red | apagado = sin red nueva, uso normal intacto |
| Permisos de espacio/herramienta por par | permisos de federación del operador | sin permiso = deniega | conceder espacio o `guild.tool` exacto | compartir normal sin fricción extra |
| Revocación de miembro | `revoked` por miembro | `false` | `true` | deniega aunque el túnel siga llegando |

Tests que lo demuestran: juez determinista (348 benignos `SAFE`,
interruptor leído de TOML y apagable), Nebula (alcanzable ≠ autorizado,
uso normal con permiso pasa, dispatch peligroso deniega sin interruptor y
pasa con él, círculo apagado deniega), kit (dry-run sin ejecutar, sin
imagen no descarga nada, plantillas solo-lectura/sin red por defecto).
