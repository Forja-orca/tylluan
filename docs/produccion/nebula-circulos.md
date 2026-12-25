# Círculos Nebula — sidecar entre hogares (bloque 9)

Licencia: **Nebula (slackhq/nebula) MIT**. Es un sidecar externo que
instala el operador en cada hogar; Tylluan no lo enlaza, no lo empaqueta y
no lo arranca solo. Tylluan emite el YAML por miembro y el plan de
certificados (`nebula-cert`). Desde oleada3-D la autorización está
cableada en la ruta viva: recepción (receive/pull/both/auto-sync), envío
(push/both/auto-sync), export HTTP y dispatch P2P consultan
`federation::nebula::authorize_peer` antes de aceptar/enviar hechos o
ejecutar una herramienta de otro hogar, con el miembro ligado al par
autenticado (token o clave Noise), nunca a un nombre autodeclarado, y
denegado auditado en lenguaje llano.

## Encender la puerta en tylluan.toml

Sin esta sección, o con `enabled = false`, la federación sigue como
siempre con los permisos por par (sin fricción). Encendida, solo
replican los miembros ligados a un par autenticado y solo los espacios
de `shared_spaces` que además estén concedidos a ese par; un par
aprobado que no sea miembro deja de replicar (puerta dura solo en el
efecto externo; la lectura/escritura local no se toca). Apagarla
devuelve el uso normal.

```toml
[federation.circle]
enabled = true               # defecto: sin sección o false = no manda
name = "familia"
shared_spaces = ["familia"]  # qué puede replicarse; vacío = nada
# allow_dangerous_dispatch = false  # puerta dura bash/filesystem/code
[[federation.circle.members]]
name = "casa-b"
peer = "casa-b"              # par de federación autenticado ligado (defecto: name)
groups = ["tylluan-familia"]
# revoked = false            # true: deniega aunque el túnel siga llegando
# cert_not_after_unix = 0    # caducidad del certificado, si la declaras
[[federation.circle.members]]
name = "casa-a"
```

**Alcanzable ≠ autorizado.** El túnel solo deja llegar al puerto de
Tylluan (47004) entre miembros. Qué espacios se comparten y qué
herramientas se pueden ejecutar lo deciden los permisos de federación del
operador (`federation::nebula::authorize`), con revocación y caducidad.

## Interruptores del operador

| Puerta | Config | Defecto | Cómo cambiarlo | Efecto |
|---|---|---|---|---|
| Círculo (puerta viva) | `[federation.circle] enabled` en tylluan.toml | sin sección / `false` | `true` cuando quieras la puerta | apagado = federación normal con permisos por par; encendido = solo miembros ligados replican |
| Qué se replica | `shared_spaces` | vacío = nada | lista de espacios | intersección con el permiso del par y su dirección |
| Miembro ↔ par | `peer` en cada miembro | el propio `name` | nombre del par autenticado | identidad desde token/Noise, nunca autodeclarada |
| Círculo (emisión) | `enabled` en el JSON del círculo | `false` | `true` cuando quieras red | apagado = sin red nueva; el uso normal no cambia |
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

Probado (simulación local honesta, sin túnel real): validación del
círculo, YAML determinista con firewall mínimo, plan de certificados
CA+firma, matriz de alcanzabilidad de dos hogares, autorización (sin
permiso deniega, revocado/caducado deniega, uso normal con permiso pasa,
dispatch peligroso con puerta dura e interruptor) y, desde oleada3-D,
la puerta en ruta viva con dos nodos locales: miembro ligado replica
solo `shared_spaces`, par aprobado no miembro denegado y auditado en
llano en recepción/envío/export/dispatch P2P, impostor que se
autodeclara miembro denegado, sin círculo y con círculo apagado el uso
normal sigue sin fricción, y la lectura local intacta.

**No probado**: túnel Nebula real entre dos hogares/VM (ni loopback con
sidecar: no había binario Nebula en la máquina de la oleada), NAT
traversal y `nebula -test` con el binario real. La puerta de
autorización sí está en vivo; la alcanzabilidad overlay sigue siendo
del sidecar del operador y su checklist de abajo.

Checklist VM declarada (dueño: quien tenga dos VM/hogares; evidencia:
salida de comandos, no afirmaciones):

- [ ] Instalar Nebula (MIT) en VM-A, VM-B y faro; anotar versión.
- [ ] `nebula-cert` según el plan; `nebula -config <m>.yml -test` en verde ×3.
- [ ] `ping 10.42.0.3` desde casa-a y `curl http://10.42.0.3:47004/health`.
- [ ] Puerto no permitido (p.ej. 22) inalcanzable por el overlay.
- [ ] Revocar un miembro y comprobar denegado en autorización.
- [ ] Anotar RSS del sidecar en reposo en cada hogar.
