<p align="center">
  <img src="docs/assets/hero/2026-11-01_guardianes.jpg" alt="Ilustración: una gran lechuza azul con un círculo mágico luminoso extiende las alas sobre una sala de piedra con runas mientras un grupo de pequeños personajes con armadura, un gólem, animales, una langosta y un robot espera listo" width="760">
</p>

<p align="center">
  <img src="assets/branding/logo.jpg" alt="Tylluan" width="140">
</p>

<h1 align="center">Tylluan</h1>

<p align="center">
  <strong>Memoria local, un grafo de conocimiento y ejecución de herramientas protegida para agentes de IA.</strong><br>
  Un solo binario de kernel. Funciona en tu máquina. Compatible con clientes MCP.
</p>

<p align="center">
  <a href="https://github.com/forja-orca/tylluan/actions/workflows/ci.yml"><img src="https://github.com/forja-orca/tylluan/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green.svg" alt="Licencia MIT"></a>
  <img src="https://img.shields.io/badge/version-0.17.4-blue.svg" alt="v0.17.4">
  <img src="https://img.shields.io/badge/MCP-native-purple.svg" alt="MCP nativo">
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>Español</strong>
</p>

---

Tylluan es un servidor local al que se conectan tus herramientas de IA por [MCP](https://modelcontextprotocol.io) o por REST. Les da tres cosas que no tienen por sí solas:

- **Memoria que sobrevive a la sesión.** Se guarda en un fichero SQLite de tu disco. La búsqueda por palabras funciona sin ningún modelo y en cualquier idioma; la similitud vectorial y el grafo de conocimiento necesitan un perfil de embeddings, y esos modelos son de inglés (el perfil `clinic` usa `bge-small-en-v1.5`; el predeterminado `mxbai-embed-large` es un modelo de inglés). La calidad de la búsqueda se está arreglando: ver [Dónde está](#dónde-está-y-adónde-va).
- **Herramientas que se ejecutan de verdad.** Shell, git, ficheros, Docker, búsqueda web, bases de datos y más, a través de [46 guilds](guilds/README.md) («gremios», programas de herramientas independientes). `tylluan_do` tiene un modo de plan (simulación), y las llamadas hechas por las herramientas MCP quedan auditadas.
- **Un lugar compartido para varios agentes.** Los clientes que conectas con el token del operador comparten la memoria y pueden hablar en canales comunes.

Tú pones el modelo y el cliente (Claude Code, Cursor, VS Code, …). Tylluan no trae ningún modelo de lenguaje propio; sus modelos de embeddings (opcionales) se ejecutan en local. No es una aplicación de chat ni un framework de agentes.

> **Software de investigación.** Tylluan ejecuta comandos reales en tu máquina y no ha pasado ninguna auditoría de seguridad independiente de terceros. Lee [Seguridad](#seguridad-qué-protege-y-qué-no) y [DISCLAIMER.md](DISCLAIMER.md) antes de poner algo sensible a su alcance.


## Dónde está y adónde va

Tylluan se está reduciendo a lo que puede hacer bien: **herramientas básicas, memoria protegida, una shell de defensa, un ordenador desechable para el agente y un enlace cifrado entre instancias de Tylluan.** En los diagramas, el color significa que existe en la rama `main`; atenuado y discontinuo significa que es el objetivo y **todavía no está construido**. La última release, v0.17.4, es anterior a `main`.

<p align="center">
  <img src="docs/assets/how-it-fits.es.svg" alt="Cómo encaja Tylluan. Existe hoy: los clientes MCP y REST y el panel web llegan al control de acceso (token, roles, auditoría) y a la shell de defensa; tylluan-cli join da de alta agentes; tylluan_do lleva peticiones en lenguaje normal a 46 gremios, a la memoria y a los canales de Coloquio. Sin construir: modo programa, un ordenador desechable en microVM, un enlace cifrado con iroh y un canal de invitado que nunca entra en la memoria." width="100%">
</p>

**Problemas conocidos hoy**

- **La búsqueda cambió; el cambio por sí solo no subió la nota.** Antes exigía que aparecieran todas las palabras de la consulta (8 de 40 en nuestro banco privado de preguntas sobre notas reales). Ahora casa cualquier palabra y ordena con BM25, sin palabras vacías en español e inglés; fuera del kernel eso acertó 25 de 40. Dentro del kernel, medido el 2026-12-28, el mismo banco anotó 25 de 40 con el comportamiento viejo y 25 de 40 con el nuevo, con los vectores apagados: el cambio por sí solo no lo mejoró. El banco aún no corre en CI y la nota se medirá con los vectores encendidos, así que el objetivo de abajo sigue abierto.
- **El mantenimiento ahora archiva en vez de borrar (en `main`, aún sin publicar).** Compilaciones anteriores de `main` eliminaron 2.174 nodos de una copia de una base real en un solo arranque. Con el arreglo, una copia de 21.742 nodos no perdió ninguno en 81 minutos y dos ciclos de mantenimiento. Copia la carpeta `data/` antes de actualizar.
- **Un agente recién aprobado puede hacer poco.** [`tylluan-cli join`](docs/guides/JOIN.md) lo conecta sin copiar tokens, pero por defecto entra como `reader`: no puede guardar recuerdos ni usar la mayoría de los gremios hasta que le des un rol más amplio.
- Un gremio (`repo_import`) no respondió en nuestra última comprobación; los otros 45 sí.

**En construcción, en este orden**

| Objetivo | Hecho cuando |
|---|---|
| Mejor búsqueda, sin descargar modelos | 25 de 40 o más dentro del kernel, comprobado por CI |
| Un producto más pequeño y una primera instalación limpia | una instalación nueva empieza con la memoria vacía |
| Modo programa: el agente escribe un programa sobre todas las herramientas | con 500 herramientas el contexto del modelo no crece |
| Un ordenador desechable (microVM) para ejecutar sin riesgo | un script destructivo corre dentro y tu equipo queda intacto |
| Que los agentes que apruebas puedan usarlo todo | un agente aprobado guarda recuerdos y usa gremios sin editar la configuración |
| Invitados de otro Tylluan por un enlace cifrado | el invitado habla en su canal y no ve nada más |

El ordenador desechable se ha probado con [microsandbox](https://github.com/superradcompany/microsandbox) en un Windows 11 limpio dentro de una máquina virtual: el aislamiento aguantó; crear una máquina tardó de 14 a 30 s y una orden en una ya encendida cerca de 1 s. Todavía no forma parte de Tylluan.

## Instalación

| Plataforma | Binario de la release |
|------------|-----------------------|
| Linux x86_64 | `tylluan-x86_64-unknown-linux-gnu.tar.gz` |
| Windows x86_64 | `tylluan-x86_64-pc-windows-msvc.tar.gz` |

Estas son las dos únicas plataformas que Tylluan prueba y soporta: **Windows x86_64 y Linux x86_64 (WSL incluido)**. Las releases publicadas hasta la 0.17.x incluyen además binarios para macOS (Apple Silicon) y Linux ARM64: siguen disponibles en la [página de releases](https://github.com/forja-orca/tylluan/releases), pero desde ahora no se prueban ni se soportan.

```bash
# Linux (WSL incluido) — fijado a la release v0.17.4, no a la rama main
curl -fsSL https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.sh | bash

# Windows (PowerShell)
irm https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.ps1 | iex
```

El instalador descarga el tarball de esa release, verifica su SHA-256 contra el
manifiesto externo `checksums.txt` de la release **antes** de extraer nada y
rechaza miembros del archivo fuera de una lista blanca. Si prefieres comprobarlo
a mano: descarga el tarball y `checksums.txt` de la
[página de releases](https://github.com/forja-orca/tylluan/releases), ejecuta
`sha256sum -c checksums.txt`, o verifica la procedencia con
`gh attestation verify <tarball> -R Forja-orca/tylluan`.

### Windows, explicado sin tecnicismos

Si nunca has usado una terminal, esto es todo lo que hay. Abre **PowerShell** (menú Inicio, escribe
`PowerShell`), pega la línea de arriba y pulsa Intro. Descarga Tylluan en tu carpeta de usuario
(`~/.tylluan/bin`).

- Si a tu equipo le falta **Python 3.11**, el instalador pregunta antes y lo instala
  dentro de tu carpeta de usuario; tu propio Python no se toca. La única excepción a
  «nada en todo el sistema» es el **runtime de Visual C++**: si falta, el instalador
  pide tu consentimiento y lo instala para todo el sistema (Windows puede pedir
  permisos de administrador), porque sin él los binarios de Tylluan no arrancan.
  Decir que no está bien: el instalador imprime el comando exacto para hacerlo tú.
- Tarda unos **6 minutos**, y el **primer arranque** necesita **hasta 5 minutos** más mientras
  prepara los modelos locales. La ventana puede parecer colgada; es normal.
- Cuando funcione verás el mensaje literal `Tylluan ... is running at http://127.0.0.1:47004`. Más
  tarde, `curl http://127.0.0.1:47004/health` responde `"status":"ok"` mientras está en marcha.
- **Si algo falla**, la ventana se queda abierta: la última línea `FAIL` dice qué falta y el comando
  exacto que lo arregla. Copia esa línea cuando pidas ayuda. Si se paró antes de imprimirla, vuelve
  a ejecutar el mismo comando: repetirlo es seguro.

Esto deja `tylluan-nexus` (el kernel) y `tylluan-cli` en `~/.tylluan/bin/` y los añade al `PATH`. Abre una terminal nueva después.

El kernel no necesita Rust, Python ni Node. Los 46 guilds que hay detrás de `tylluan_do` son programas Python y necesitan **Python 3.11 o posterior (CI prueba 3.12) y FastMCP**. Los instaladores crean `~/.tylluan/.venv` e instalan ahí esas dependencias desde el fichero con hashes fijados `guilds/requirements-hashes.txt` (una vez, necesita red, nunca toca el Python de tu sistema); el kernel prefiere ese intérprete por sí solo. `--skip-guild-deps` / `-SkipGuildDeps` salta el paso, y si una release viniera sin el fichero de hashes el instalador se niega a instalar nada con pip. Sin las dependencias esos guilds no arrancan y `/api/v1/doctor` informa `degraded`. La memoria y la búsqueda funcionan sin Python.

Para compilar desde el código fuente, consulta [docs/getting-started/QUICKSTART.md](docs/getting-started/QUICKSTART.md).

## Arrancar y conectar

El instalador ya hizo los dos pasos: escribió la configuración
(`tylluan-cli install --profile portable`) y dejó el kernel en marcha. Compruébalo:

```bash
curl -s http://127.0.0.1:47004/health
```

Debe responder `"status":"ok"`. El panel lo sirve el mismo kernel: abre
<http://127.0.0.1:47004/> en tu navegador (los binarios publicados lo llevan
embebido desde v0.17.4; ver más abajo). Para arrancarlo tú más tarde —siempre en
este orden, primero instalar y después arrancar—:

```bash
tylluan-cli install --profile portable   # solo la primera vez: escribe la configuración
tylluan-cli start
```

Si arrancas sin configuración, el primer arranque carga el modelo de embeddings
por defecto, y esa carga en frío tardó unos 52 s en nuestra prueba (un Xeon
E5-2680 v4 sin fichero de configuración); el CLI espera 180 s a que el kernel
responda, así que termina por arrancar: instalar antes solo te ahorra esa espera.
El kernel escucha en `127.0.0.1:47004`. La autenticación está activada por
defecto: en el primer arranque crea un token en `~/.tylluan/.tylluan-token` (el
directorio desde el que el instalador arranca el kernel; si lo arrancas tú desde
otro sitio, el token es `.tylluan-token` en ese directorio). Mantén ese fichero
en privado: quien tenga el token puede ejecutar herramientas en tu máquina.

Conecta un cliente por Streamable HTTP en `/mcp`, enviando el token en una
cabecera `Authorization`. Para Claude Code:

```bash
claude mcp add --transport http tylluan http://127.0.0.1:47004/mcp \
  --header "Authorization: Bearer $(cat ~/.tylluan/.tylluan-token)"
```

En Windows PowerShell:

```powershell
claude mcp add --transport http tylluan http://127.0.0.1:47004/mcp --header "Authorization: Bearer $(Get-Content $env:USERPROFILE\.tylluan\.tylluan-token)"
```

Los demás clientes usan la misma URL y cabecera. Para Cursor, VS Code, Claude
Desktop y otros mira [integrations/](integrations/) para ver configuraciones de
ejemplo (leen el token de la variable de entorno `TYLLUAN_TOKEN`) y
[docs/guides/DEV_MODE_OFF_GUIDE.md](docs/guides/DEV_MODE_OFF_GUIDE.md) para saber
dónde toma el token cada cliente. Usa `127.0.0.1`, no `localhost`: en Windows
`localhost` puede resolverse primero a IPv6 y no encontrar el kernel.

## Pruébalo

```bash
TOKEN=$(cat ~/.tylluan/.tylluan-token)

# Guardar una memoria
curl -X POST http://127.0.0.1:47004/api/v1/memory/write \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"content": "Tylluan guarda mis notas en un fichero SQLite local."}'

# Recuperarla (el perfil `portable` por defecto busca solo palabras clave y deben aparecer todas)
curl "http://127.0.0.1:47004/api/v1/memory/search?q=notas" \
  -H "Authorization: Bearer $TOKEN"
```

Desde un cliente MCP no llamas a estos endpoints. Le pides a tu agente que recuerde o recupere algo, o que ejecute una tarea («muéstrame los últimos 10 commits de este repositorio»), y usa las herramientas de abajo.

## Las cinco herramientas

Con la configuración por defecto de la rama `main` actual, cada cliente conectado ve exactamente estas cinco herramientas, por muchos gremios que haya debajo.

| Herramienta | Qué hace |
|-------------|----------|
| `tylluan_do` | Ejecuta una tarea descrita en lenguaje natural enrutándola a un gremio |
| `tylluan_remember` | Guarda conocimiento |
| `tylluan_recall` | Busca en la memoria a largo plazo (palabras clave; vectores y grafo con un perfil de embeddings) |
| `tylluan_think` | Razona sobre el grafo de conocimiento |
| `tylluan_graph` | Operaciones directas sobre el grafo: tripletas, caminos, PageRank |

<p align="center">
  <img src="docs/assets/memory-flow.es.svg" alt="Memoria. Existe hoy: tylluan_remember pasa un filtro de inyección y se guarda en SilvaDB; tylluan_recall hace una búsqueda ordenada por cualquier palabra (BM25, sin modelos), opcionalmente vectores y grafo, una puerta de coherencia filtra los resultados, y nada se borra solo: el mantenimiento archiva en vez de borrar." width="100%">
</p>

## Perfiles

Un binario de kernel, tres configuraciones que cambian calidad de recuperación por consumo.

| Perfil | Embeddings | Descarga extra de modelo | Medido |
|--------|-----------|----------|--------|
| `portable` (perfil de instalación por defecto) | ninguno, solo búsqueda por palabras clave BM25 | 0 MB | tiempo de arranque en Windows y memoria, abajo |
| `clinic` | BGE-Small, 384 dimensiones | unos 134 MB (tamaño del `model.onnx` que se carga, medido el 2026-11-29) | sin medir |
| `server` | mxbai-embed-large, 1024 dimensiones | 1,34 GB (`onnx/model.onnx` = 1.336.854.282 B en `mixedbread-ai/mxbai-embed-large-v1`) | sin medir |

`portable` se midió el 2026-10-26 con la release publicada v0.17.1 de Windows x86_64 (una descarga de 15,4 MB), en cuatro arranques en frío con la base de datos vacía: operativo a los 12,8 a 16,8 s, de 38,7 a 40 MB residentes, y ninguna conexión de red saliente ni socket UDP no local en los 10 segundos posteriores a estar operativo. Esa máquina no estaba en reposo (había un kernel de producción y herramientas de desarrollo en marcha), así que lee el tiempo de arranque como un máximo. El script es [scripts/measure_portable_start.ps1](scripts/measure_portable_start.ps1); la máquina y las ejecuciones en bruto están en [portable_start_2026-10-26.json](docs/reference/measurements/portable_start_2026-10-26.json). Linux (incluido WSL) **no** se ha medido con este script: los datos de arriba son solo de Windows x86_64.

Para cambiar de perfil, para primero el kernel y ejecuta `tylluan-cli install --profile server --force`. Sobrescribe `tylluan.toml` y arranca un kernel en el puerto por defecto, así que no dejes otro kernel en marcha. `tylluan-cli start --setup` puede elegir un perfil según tu RAM y GPU.

## Por qué Tylluan, y por qué no

**Por qué**

- Tu memoria es un fichero SQLite que puedes abrir con cualquier herramienta SQLite. Sin cuenta, sin clave de API, sin un servicio que mantener vivo.
- Un único binario de kernel compilado, nativo de MCP, compartido por todos los clientes que conectes.
- Local por defecto: los embeddings se calculan dentro del propio proceso con ONNX Runtime, y enrutar una tarea a un gremio usa embeddings locales (puntuación por palabras clave en el perfil `portable`), no un modelo en la nube.

**Por qué no**

- Mem0, Letta, Zep, Cognee y otros llevan años en producción y tienen comunidades más grandes. Tylluan es joven; v0.17.4 es su última release.
- No es un servicio alojado. No hay panel de equipo, ni copias de seguridad gestionadas, ni soporte. El dashboard local en React **sí** va embebido en los binarios publicados desde v0.17.4: tras instalar, abre <http://127.0.0.1:47004/>. Si compilas desde el código, añade `--features bundled-dashboard` o el kernel no servirá panel.
- No está endurecido para redes hostiles. Mantenlo en `127.0.0.1`.
- Varios gremios necesitan Python 3.11 o posterior, y algunos (la búsqueda web, por ejemplo) salen a internet cuando se lo pides.

**Calidad de recuperación.** En una prueba pública, LongMemEval-S (50 preguntas), con un modelo de embeddings, `main` obtuvo Recall@5 84 % con el modelo por defecto `mxbai-embed-large` ([en bruto](benchmarks/longmemeval_2026-11-07_mxbai.json)) y 82 % con BGE-M3 ([en bruto](benchmarks/longmemeval_2026-11-07_bgem3.json)), medido el 2026-11-07. Es un conjunto pequeño y dice poco del uso diario: en nuestras propias notas el resultado es mucho peor (ver [problemas conocidos](#dónde-está-y-adónde-va)).

## Seguridad: qué protege y qué no

- **Red.** Por defecto el kernel escucha solo en `127.0.0.1`. No combines nunca `host = "0.0.0.0"` con `dev_mode = true`, que sería una shell remota sin autenticación en tu red; si lo haces, el kernel registra una advertencia crítica y fuerza el host de vuelta a `127.0.0.1`.
- **Autenticación.** Activada por defecto (`dev_mode = false`). Toda llamada a la API y a MCP necesita el token, salvo una lista pública corta: la comprobación de salud, el descubrimiento, los ficheros estáticos del dashboard y cuatro endpoints bajo `/api/` (ping de federación, envío y recepción de sincronización de federación, y el sondeo MCP). La lista exacta es `is_public_bypass_path` en `crates/tylluan-kernel/src/transport/http/auth.rs`.
- **Peticiones desde páginas web.** Una página abierta en tu navegador podría hablar con el kernel en `127.0.0.1`. Desde v0.17.2 las cinco rutas MCP y SSE (`/messages`, `/mcp`, `/api/v1/mcp`, `/sse`, `/sse/download`) y toda ruta bajo `/api/v1/` que no sea GET ni HEAD rechazan con 403 las peticiones con un `Origin` o `Host` no local, y el endpoint MCP exige `Content-Type: application/json`. Si usas v0.17.1, mantén `dev_mode = false`: una página web no tiene tu token, así que no puede llamar a un kernel autenticado.
- **Envenenamiento de memoria.** Una puerta de coherencia filtra lo que devuelve `tylluan_recall`, con comprobaciones deterministas de patrones, procedencia y deriva. Un clasificador opcional basado en un modelo, para los casos ambiguos, está desactivado por defecto; si lo activas, puede poner en cuarentena o rebajar una memoria. El endpoint REST de búsqueda simple todavía no pasa por esa puerta.
- **Herramientas.** Los gremios se ejecutan como procesos normales del sistema operativo con los permisos de tu usuario. Existe un sandbox opcional de Docker (`[security.sandbox]` en `tylluan.toml`, necesita Docker) que puede aislar los gremios bash y code, o todos en su perfil `strict`. Está desactivado por defecto, así que de fábrica un gremio puede hacer todo lo que puedes hacer tú. Las llamadas a herramientas hechas a través de las herramientas MCP se escriben en un registro de auditoría encadenado por hash; el endpoint REST directo para llamar a un gremio todavía no se audita, y una escritura de auditoría que falla se registra como advertencia en lugar de detener la llamada.
- **No cubierto.** No hay auditoría de seguridad independiente de terceros. La sincronización entre instancias está pensada para una red local o tu propia VPN, no para internet abierto.

Cómo informar de una vulnerabilidad: [SECURITY.md](SECURITY.md). Modelo de amenazas: [docs/concepts/SECURITY.md](docs/concepts/SECURITY.md).

## Conectar dos Tylluan

**Hoy:** el código de `main` puede sincronizar memorias entre instancias en una red local o una VPN privada, con pares aprobados uno a uno ([documento](docs/concepts/FEDERATION.md)). No se ha probado en internet abierto y **se va a retirar**.

**Objetivo:** en lugar de sincronizar memorias, un agente podrá visitar otro Tylluan como invitado y hablar en un canal compartido, por un enlace cifrado hecho con [iroh](https://github.com/n0-computer/iroh), sin abrir puertos. Los mensajes de invitado no entrarán nunca en la memoria. Sin construir.

## Parar, tus datos, desinstalar

- **Parar:** `tylluan-cli stop`. Con la autenticación activada necesita el token: pasa `--token`. Si hay más de un kernel en marcha, pasa también `--port` (o `--data-dir`) para parar el correcto.
- **Tus datos:** la base SQLite es `./data/tylluan.db` relativa al directorio desde el que se arrancó el kernel, con el resto de sus ficheros en `data/` allí. Haz una copia de esa carpeta con el kernel parado.
- **Desinstalar:** para antes el kernel (`tylluan-cli stop`) y haz copia de tus datos. Ejecuta `bash scripts/uninstall.sh` (Linux/macOS) o `powershell -File scripts/uninstall.ps1` (Windows): quita los lanzadores de `~/.tylluan/bin` y **conserva tus recuerdos**, el grafo y el token. Solo `--purge` (o `-Purge`) borra datos, y lo hace tras pedirte que escribas `BORRAR` y después de una copia con fecha. Luego quita la entrada de `PATH` que añadió el instalador. Si pierdes el token, borra `.tylluan-token` y reinicia: se genera uno nuevo y hay que dárselo otra vez a cada cliente.

## Estado

- **Última release:** v0.17.4 (2026-11-23). El trabajo posterior vive en `main`; consulta [CHANGELOG.md](CHANGELOG.md).
- **Tests:** 2619 tests entre el kernel de Rust (lib), `tylluan-link` y `tylluan-fsrs`, que CI ejecuta en cada push junto con clippy, `cargo-deny`, el lint de Python y la suite de auditoría de seguridad.
- **Qué está planificado y qué no:** [ROADMAP.md](ROADMAP.md). Estado actual de cada afirmación: [STATUS.md](STATUS.md).
- **Plataformas:** Windows x86_64 y Linux x86_64 (WSL incluido) — las dos únicas que probamos y soportamos. CI ejecuta los tests en Linux x86_64 y el workflow de release construye solo esos dos destinos (macOS y Linux ARM64 se retiraron, D221). La medición de arranque de arriba se tomó en Windows x86_64.

## Documentación

| | |
|---|---|
| [Quickstart](docs/getting-started/QUICKSTART.md) | Configuración, autenticación, resolución de problemas, compilar desde el código |
| [Arquitectura](docs/concepts/ARCHITECTURE.md) | Cómo encajan las piezas |
| [Guilds](guilds/README.md) | Los 46 programas de herramientas detrás de `tylluan_do` |
| [Decisiones de arquitectura](docs/reference/adr/) | Por qué las cosas son como son |
| [Contribuir](CONTRIBUTING.md) | Cómo ayudar |

## Licencia

[MIT](LICENSE).
