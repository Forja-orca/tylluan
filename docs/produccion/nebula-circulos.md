# Círculos Nebula — sidecar entre hogares (bloque 9)

Licencia: **Nebula (slackhq/nebula) MIT**. Es un sidecar externo que
instala el operador en cada hogar; Tylluan no lo enlaza, no lo empaqueta y
no lo arranca solo. Tylluan emite el YAML por miembro y el plan de
certificados (`nebula-cert`). LIMITE (F oleada2, bloque 9 NO cerrado):
`federation::nebula::authorize` es el contrato de autorización testeado,
pero HOY no está cableado en la ruta viva de recepción/dispatch de
federación — ninguna petición real lo consulta todavía. No contar la
autorización por círculo como protección activa hasta ese cableado
(config del círculo en `tylluan.toml`, apagada por defecto, identidad del
miembro ligada al par autenticado) con tests de ruta viva.

**Alcanzable ≠ autorizado.** El túnel solo deja llegar al puerto de
Tylluan (47004) entre miembros. Qué espacios se comparten y qué
herramientas se pueden ejecutar lo deciden los permisos de federación del
operador (`federation::nebula::authorize`), con revocación y caducidad.

## Interruptores del operador

| Puerta | Config | Defecto | Cómo cambiarlo | Efecto |
|---|---|---|---|---|
| Círculo | `enabled` en el JSON del círculo | `false` | `true` cuando quieras red | apagado = sin red nueva; el uso normal no cambia |
| Puerto Nebula | `nebula_port` | 4242 | tu puerto UDP | escucha del sidecar en cada hogar |
| Puerto Tylluan | `tylluan_port` | 47004 | si tu kernel usa otro | único puerto TCP que el firewall deja pasar |
| Dispatch peligroso | `allow_dangerous_dispatch` | `false` | `true` a sabiendas | puerta dura: sin esto, bash/filesystem/code entre hogares se deniega aunque esté en la lista |
| Permisos por par | permisos de federación (espacios y `guild.tool`) | sin permiso = deniega | conceder espacio/herramienta exacta | compartir normal sin fricción extra |
| Revocación | `revoked` por miembro | `false` | `true` | deniega aunque el túnel siga llegando |

## Ejemplo: dos hogares + faro

Fichero del círculo, p. ej. circulo-familia.json (el faro puede ser un VPS pequeño o un hogar con IP
pública; los hogares no necesitan abrir puertos):

```json
{
  "name": "familia",
  "cidr": "10.42.0.0/24",
  "enabled": true,
  "lighthouse": "faro",
  "lighthouse_endpoint": "faro.tu-dominio.example (puerto UDP 4242 de Nebula)",
  "members": [
    {"name": "faro",   "overlay_ip": "10.42.0.1"},
    {"name": "casa-a", "overlay_ip": "10.42.0.2"},
    {"name": "casa-b", "overlay_ip": "10.42.0.3"}
  ]
}
```

```bash
tylluan-cli nebula check --config circulo-familia.json
tylluan-cli nebula emit  --config circulo-familia.json --out ./circulo-familia
# En TU máquina (la clave CA no viaja): ejecuta los comandos de
# circulo-familia/plan-certificados.json con nebula-cert (MIT).
# Copia a cada hogar su .yml + .crt + .key + ca.crt, y valida:
nebula -config casa-a.yml -test
# Arranca el sidecar en cada hogar (systemd/servicio, decisión del operador):
nebula -config casa-a.yml
```

Emitir no sobrescribe sin `--force`. Ningún fichero emitido contiene
claves: solo rutas relativas y el plan de comandos.

## Qué está probado y qué no (límites)

Probado en esta oleada (simulación local honesta, sin túnel real):
validación del círculo, YAML determinista con firewall mínimo, plan de
certificados CA+firma, matriz de alcanzabilidad de dos hogares y
autorización (sin permiso deniega, revocado/caducado deniega, uso normal
con permiso pasa, dispatch peligroso con puerta dura e interruptor).

**No probado / no cableado**: túnel Nebula real entre dos hogares/VM,
NAT traversal, `nebula -test` con el binario real y la consulta de
`authorize` en la ruta viva de federación. El bloque 9 queda como
emisión+contrato testeado, NO cerrado como protección en vivo.

Checklist VM declarada (dueño: quien tenga dos VM/hogares; evidencia:
salida de comandos, no afirmaciones):

- [ ] Instalar Nebula (MIT) en VM-A, VM-B y faro; anotar versión.
- [ ] `nebula-cert` según el plan; `nebula -config <m>.yml -test` en verde ×3.
- [ ] `ping 10.42.0.3` desde casa-a y `curl http://10.42.0.3:47004/health`.
- [ ] Puerto no permitido (p.ej. 22) inalcanzable por el overlay.
- [ ] Revocar un miembro y comprobar denegado en autorización.
- [ ] Anotar RSS del sidecar en reposo en cada hogar.
