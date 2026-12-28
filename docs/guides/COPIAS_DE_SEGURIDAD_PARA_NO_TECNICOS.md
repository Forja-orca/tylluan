# Copias de seguridad y restauración explicadas sin tecnicismos

> Para quien usa Tylluan a diario pero no programa. Si buscas el procedimiento
> técnico completo (simulacro mensual, instancia efímera, rutas del manifiesto),
> lee `RUNBOOK_RESTORE.md`, que está en esta misma carpeta.

## 1. Qué es una copia de seguridad de Tylluan

Tylluan guarda tu memoria y el estado del hub en varios ficheros de base de datos
(las "bases"): conversaciones y recuerdos, perfiles de agentes, contratos,
coloquio, auditoría, etc. Una **copia de seguridad** es una carpeta con una
fotografía consistente de esas bases más un fichero `backup-manifest.json` que
describe qué se copió.

- La copia se puede hacer **con Tylluan encendido**: no interrumpe nada.
- Copia **todas las bases** del hub (las 15 conocidas y cualquier otra
  `.db` que haya en la carpeta de datos). Si una base existe pero no se
  puede copiar, el comando **falla** en vez de entregar una copia parcial
  como si fuera buena. El manifiesto (`backup-manifest.json`) lleva la
  huella SHA-256 de cada fichero y anota cualquier base que faltara.
- **No** copia tus secretos salvo que se lo pidas explícitamente (ver punto 5).
- Un backup que nunca se ha restaurado no es un backup de verdad: haz una
  prueba de restauración de vez en cuando (punto 6).

## 2. Antes de empezar

1. Abre una terminal (PowerShell en Windows, Terminal en Linux/macOS) en la
   carpeta donde está tu `tylluan.toml` (la carpeta desde la que arrancas
   Tylluan).
2. Comprueba que el programa responde:

   ```
   tylluan-cli --help
   ```

3. Elige una **carpeta de destino** para la copia, fuera del disco donde está
   instalado el programa y, a ser posible, en otro disco o USB. En los ejemplos
   se escribe `<carpeta-de-destino>`: sustitúyelo por la ruta que elijas.

## 3. Hacer la copia

```
tylluan-cli backup <carpeta-de-destino>
```

Ejemplo de cómo se lee: si quieres guardarla en una carpeta llamada
`copias\2026-10-31`, escribe esa ruta en lugar de `<carpeta-de-destino>`.

Qué debe aparecer:

- una línea por cada base copiada (`✅ ... (db, N bytes)`);
- al final, `N database(s) backed up` y la ruta del `backup-manifest.json`.

Si avisa de que una base falta ("not found"), esa base no existía en ese
momento y queda anotada en el manifiesto: la copia está **incompleta** y
la comprobación del punto 6.2 la dará por fallida. Revisa que estás
lanzando el comando desde la carpeta correcta. Con `--require-all`, el
comando se niega a copiar si falta cualquier base esperada:

```
tylluan-cli backup <carpeta-de-destino> --require-all
```

### 3.1. Copia cifrada (recomendado si sale de casa)

```
TYLLUAN_BACKUP_KEY=<64 caracteres hexadecimales> tylluan-cli backup <carpeta-de-destino> --encrypt --require-all
```

- La clave se pasa por variable de entorno, nunca como argumento.
- Si pides cifrado y la clave falta o no vale, **no se escribe nada**:
  jamás una copia en claro en silencio. Lo mismo si tu `tylluan.toml`
  pide `encrypt_at_rest = true` y olvidas `--encrypt`.
- Guarda la clave **fuera** de la copia (papel en casa, gestor de
  contraseñas): sin ella la copia cifrada no se puede restaurar.

## 4. Guardar la copia en un USB

Conecta el USB y copia **la carpeta entera** (no solo los `.db`: el manifiesto
también hace falta). En Windows:

```
xcopy "<carpeta-de-destino>" "<letra-del-USB>:\Tylluan-copia\" /E /I
```

En Linux/macOS:

```
cp -r "<carpeta-de-destino>" "<punto-de-montaje-del-USB>/Tylluan-copia"
```

Sustituye `<letra-del-USB>` o `<punto-de-montaje-del-USB>` por el del USB que
veas en tu equipo (en Windows: abre "Este equipo" en el Explorador y mira la
letra del USB). Expulsa el USB de forma segura antes de desconectarlo.

> **Nota:** `tylluan-cli stop` solo para el Tylluan de la instancia que le
> indicas (`--port`, y `--data-dir` si tu instalación guarda los datos en otra
> carpeta). Si no encuentra esa instancia, te lo dice con el mensaje
> `No hay kernel de esa instancia (puerto/carpeta); no toco otros kernels.` y
> **no para ningún otro** Tylluan.

## 5. Secretos: solo si de verdad los necesitas

La copia normal **no** incluye los ficheros sensibles (`identity.key`, `oauth_jwt_secret`, `silva.authority.key` ni `.tylluan-defense-key`). Sin `silva.authority.key`, si restauras en otro equipo la memoria antigua estará en la base pero la búsqueda no la encontrará. Si quieres
llevarlos (por ejemplo, para mudar el hub a otro equipo), añade el flag:

```
tylluan-cli backup <carpeta-de-destino> --with-secrets
```

- El comando avisa de que la copia contiene secretos. Verás que el resumen dice
  más fuentes que bases (las bases + los ficheros sensibles) y que
  las líneas de los sensibles llevan la marca `(sensible, ...)`: es correcto.
- **Guarda esa copia solo en un destino de confianza**: nunca en un
  repositorio, ni en un USB compartido, ni en la nube sin cifrar.
- Sin `--with-secrets`, esos ficheros no se copian.

## 6. Restaurar una copia

Restaurar sustituye las bases actuales por las de la copia. Antes de tocar nada,
el programa guarda una "foto" del estado actual en una carpeta
`pre_restore_<fecha>`.

### 6.1. Si vas a restaurar sobre el Tylluan que usas a diario

1. Para Tylluan:

   ```
   tylluan-cli stop --port <puerto>
   ```

   Si tu Tylluan guarda los datos en una carpeta distinta de la habitual,
   añade también `--data-dir <carpeta-de-datos>`:

   ```
   tylluan-cli stop --port <puerto> --data-dir <carpeta-de-datos>
   ```

   Con esos datos, `stop` solo para el kernel de **esa** instancia. Si no la
   encuentra (por ejemplo, porque el puerto o la carpeta no son los correctos),
   verás este mensaje y **no se parará ningún otro Tylluan**:

   ```
   No hay kernel de esa instancia (puerto/carpeta); no toco otros kernels.
   ```

   Comprueba el puerto y la carpeta, y vuelve a intentarlo. Si sigue sin
   encontrarlo, pide ayuda antes de probar otras opciones.

   (`<puerto>` es el puerto de tu kernel. Si no lo cambiaste, es el que use tu
   instalación; puedes verlo en la línea `port = ...` de la sección `[nexus]`
   de tu `tylluan.toml`, o en la salida de `tylluan-cli start`. **Ojo:**
   `tylluan-cli status` solo comprueba el puerto por defecto; si usas otro,
   puede decir "OFFLINE" aunque tu Tylluan esté encendido — no te fíes solo de
   ese comando para saber el puerto.)

2. Restaura:

   ```
   tylluan-cli restore <carpeta-de-la-copia> --port <puerto>
   ```

3. Vuelve a arrancar, con el mismo puerto:

   ```
   tylluan-cli start --port <puerto>
   ```

   (Si usas el puerto por defecto de la instalación, `tylluan-cli start` a
   secas también vale; si no, sin `--port` arrancaría en otro puerto.)

### 6.2. Si solo quieres comprobar que la copia sirve (sin tocar tu Tylluan)

Usa el simulacro (**drill**): restaura en una carpeta desechable y
comprueba la huella SHA-256 y la integridad de cada base, sin tocar tu
hub. Si un solo byte de la copia cambió, o falta alguna base, falla:

```
tylluan-cli verify-backup <carpeta-de-la-copia>
```

Para una copia cifrada, define antes `TYLLUAN_BACKUP_KEY` igual que al
crearla. Haz este simulacro **cada vez que hagas una copia** y al menos
una vez al mes con la copia que guardes fuera de casa: una copia que
nunca se ha restaurado no es una copia de verdad.

## 7. Qué pasa si Tylluan está encendido

- **Copia (`backup`)**: funciona con Tylluan encendido. No lo pares.
- **Restauración (`restore`)**: se niega si el kernel que usa ese destino está
  vivo. El mensaje es claro e incluye el **puerto** y el **PID** (el número del
  proceso) que tienes que parar, por ejemplo:

  Dos variantes posibles del mensaje (lo importante es el puerto y el PID):

  ```
  rechazando restore in situ: el kernel de este DATA_DIR sigue vivo (PID 1234, puerto <puerto>).
  Paralo primero con: tylluan-cli stop --port <puerto>
  ```

  ```
  rechazando restore in situ: el kernel parece estar vivo (health endpoint ... is responding).
  Puerto comprobado: <puerto>. PID 1234. ... paralo primero con: tylluan-cli stop --port <puerto>
  ```

  (La segunda mezcla una frase en inglés del sistema; es normal, el mensaje es
  claro: puerto y PID.)

- Un Tylluan distinto (otra instalación, otro directorio de datos) no impide
  restaurar: solo bloquea el kernel del destino que estás restaurando.

## 8. Comprobar que la copia está bien y la regla 3-2-1-1-0

- El simulacro `verify-backup` (punto 6.2) es la comprobación: huellas
  SHA-256 + integridad de cada base restaurada.
- **3-2-1-1-0**, la regla de las copias que sobreviven a un desastre:
  - **3** copias de tus datos (la que usa Tylluan + 2 copias de seguridad).
  - **2** soportes distintos (por ejemplo, el disco del equipo y un USB).
  - **1** copia fuera de casa (USB en casa de un familiar, o nube cifrada
    con tu clave: la copia `--encrypt` está hecha para eso).
  - **1** copia inmutable o desconectada (un USB que solo se conecta para
    copiar y luego se guarda: un ransomware no puede cifrar lo que no
    está conectado).
  - **0** errores sin verificar: cada copia pasa su `verify-backup`.
- La copia automática diaria del kernel vive en el mismo disco: protege
  de un borrado accidental, no de que muera el disco. La que te salva es
  la de fuera, cifrada y verificada. Esa copia automática también lleva
  manifiesto con huella SHA-256 de **solo** lo copiado en ese ciclo: si
  falta o falla alguna base, el ciclo se registra como error (nunca como
  éxito parcial), y el kernel verifica el último slot al arrancar y tras
  cada ciclo — un byte alterado hace fallar la verificación y queda en
  el log, sin bloquear el arranque. Si pides cifrado en reposo
  (`encrypt_at_rest`) y el binario no puede cifrar, la copia automática
  se niega a escribir nada en claro. En una instalación nueva que aún
  no tiene bases, el ciclo se aplaza sin inventar un manifiesto. La
  primera copia tras arrancar no espera 24 h: si nunca hubo copia sale a
  los 5 minutos y si la última venció, al minuto (reiniciar Tylluan a
  diario ya no deja sin copia automática).

## 9. Problemas frecuentes

| Mensaje | Qué significa | Qué hacer |
|---|---|---|
| `nothing backed up — no usable source database found` | No encontró bases en la carpeta desde la que lanzaste el comando | Lánzalo desde la carpeta de tu `tylluan.toml` |
| `size mismatch for ...` | La copia está incompleta o se corrompió | Vuelve a hacer el backup y cópiala de nuevo al USB |
| `rechazando restore in situ ...` | El kernel sigue vivo | Páralo con `tylluan-cli stop --port <puerto>` y repite |
| `not found` / `BACKUP INCOMPLETO` | Esa base no existía al hacer la copia y quedó anotada | Revisa la carpeta de trabajo / DATA_DIR; el drill dará la copia por fallida hasta resolverlo |
| `SHA-256 mismatch` | La copia cambió o se corrompió (aunque sea un byte) | No restaures de esa copia: usa otra y vuelve a copiar |
| `cifrado pedido pero TYLLUAN_BACKUP_KEY...` | Pediste `--encrypt` sin clave válida | Define la clave (64 hex); no se escribió nada, ni en claro |

## 10. Glosario mínimo

- **Kernel**: el programa de Tylluan que está funcionando y guarda tus datos.
- **DATA_DIR**: la carpeta donde Tylluan guarda sus bases de datos.
- **PID**: número que identifica un programa en marcha; sirve para pararlo.
- **Puerto**: número por el que tu equipo se comunica con Tylluan.
- **Manifiesto**: fichero `backup-manifest.json` que dice qué contiene la copia.
