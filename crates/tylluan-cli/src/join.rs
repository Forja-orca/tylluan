//! `tylluan-cli join`: da de alta un agente y lo conecta sin que nadie copie un
//! token. El agente pide el alta, el operador compara el codigo y aprueba
//! (`tylluan-cli agents approve <codigo>`), y el token queda en un fichero del
//! usuario que Claude Code lee en cada conexion mediante `headersHelper`.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Subcommand)]
pub enum AgentsAction {
    /// Show the enrolment requests waiting for approval
    Pending,
    /// Approve the request showing this code
    Approve {
        code: String,
        /// `pleno` (memory and every guild), `writer`, `reader`, or `invitado`
        /// (only its own guest channel)
        #[arg(long, default_value = "pleno")]
        role: String,
        /// Identity of the agent (default: the name it asked for)
        #[arg(long)]
        agent_id: Option<String>,
    },
    /// Reject the request showing this code
    Reject { code: String },
}

/// Identidades que el kernel reserva, mas las que el usa como comodin.
const RESERVED: [&str; 9] = ["admin", "anonymous", "dashboard", "jose", "operator", "agent", "system", "unknown", "mcp-client"];

/// Misma regla que el kernel para `agent_id`: asi el nombre pedido, la identidad
/// concedida y el fichero son el mismo, sin separadores ni metacaracteres.
fn check_name(name: &str) -> Result<&str> {
    let valid = (1..=40).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !RESERVED.contains(&name);
    if !valid {
        bail!("invalid name '{}': use 1-40 of a-z, 0-9, '-' or '_', not a reserved name", printable(name));
    }
    Ok(name)
}

/// Lo que llega de la red se imprime sin secuencias de terminal.
fn printable(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(100).collect()
}

/// El alta y los tokens solo viajan a este mismo equipo. `localhost` se fija a
/// 127.0.0.1 para que otro proceso no se adelante escuchando en `[::1]`.
fn check_local_url(url: &str) -> Result<(String, u16)> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("invalid URL '{url}'"))?;
    let host = match parsed.host_str() {
        Some("127.0.0.1" | "localhost") => "127.0.0.1",
        Some("[::1]") => "[::1]",
        _ => "",
    };
    let plain = matches!(parsed.scheme(), "http" | "https") && parsed.username().is_empty() && parsed.password().is_none();
    let Some(port) = parsed.port_or_known_default().filter(|_| plain && !host.is_empty()) else {
        bail!("'{url}' is not a local kernel: enrolment only works against http://127.0.0.1:<port>");
    };
    Ok((format!("{}://{host}:{port}", parsed.scheme()), port))
}

/// Sin proxy y sin redirecciones: la cabecera con el token no sale del equipo.
fn local_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?)
}

fn agents_dir(install_dir: &Path) -> PathBuf {
    install_dir.join("agents")
}

/// Un token por kernel (puerto): el de uno nunca se envia a otro.
fn token_path(install_dir: &Path, port: u16, name: &str) -> Result<PathBuf> {
    Ok(agents_dir(install_dir).join(port.to_string()).join(format!("{}.token", check_name(name)?)))
}

/// Carpeta solo del usuario (mas SYSTEM y Administradores en Windows). No basta
/// heredar el perfil: otras herramientas anaden ahi permisos de lectura.
fn restrict_to_owner(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    {
        let system32 = PathBuf::from(std::env::var_os("SystemRoot").context("no SystemRoot")?).join("System32");
        let who = std::process::Command::new(system32.join("whoami.exe")).args(["/user", "/fo", "csv", "/nh"]).output()?;
        let sid = String::from_utf8_lossy(&who.stdout)
            .rsplit('"')
            .find(|part| part.starts_with("S-1-"))
            .map(str::to_string)
            .context("cannot find the current user SID")?;
        let done = std::process::Command::new(system32.join("icacls.exe"))
            .arg(dir)
            .args(["/inheritance:r", "/grant:r"])
            .args([format!("*{sid}:(OI)(CI)F"), "*S-1-5-18:(OI)(CI)F".into(), "*S-1-5-32-544:(OI)(CI)F".into()])
            .output()?;
        if !done.status.success() {
            bail!("cannot restrict the permissions of {}", dir.display());
        }
    }
    Ok(())
}

fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    restrict_to_owner(dir)
}

/// El sitio del token se reserva ANTES de pedir el alta: se entrega una sola vez.
/// Se publica con `hard_link`, que nunca sobrescribe ni deja un fichero a medias.
struct PendingToken {
    file: std::fs::File,
    tmp: PathBuf,
    path: PathBuf,
}

impl PendingToken {
    fn reserve(path: &Path) -> Result<Self> {
        let tmp = path.with_extension(format!("token.{}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
        Ok(Self { file, tmp, path: path.to_path_buf() })
    }

    fn publish(mut self, token: &str) -> Result<()> {
        self.file.write_all(token.as_bytes())?;
        self.file.sync_all()?;
        std::fs::hard_link(&self.tmp, &self.path)
            .with_context(|| format!("cannot create {}", self.path.display()))
    }
}

impl Drop for PendingToken {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tmp);
    }
}

fn read_token(path: &Path) -> Result<String> {
    let token = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let token = token.trim();
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_graphic()) {
        bail!("{} is damaged: delete it and ask the operator to revoke the agent before joining again", path.display());
    }
    Ok(token.to_string())
}

fn headers_json(token: &str) -> String {
    json!({ "Authorization": format!("Bearer {}", token.trim()) }).to_string()
}

/// `headersHelper` se ejecuta en una shell: la ruta va entre comillas y se
/// rechaza lo que las comillas no neutralizan.
fn helper_command(exe: &str, name: &str, port: u16) -> Result<String> {
    let exe = exe.strip_prefix(r"\\?\").unwrap_or(exe);
    let unsafe_chars: &[char] = if cfg!(windows) { &['"', '%', '$', '`'] } else { &['"', '$', '`', '\\'] };
    if exe.contains(unsafe_chars) || exe.contains(['\n', '\r']) {
        bail!("the path of tylluan-cli cannot be quoted safely: {exe}");
    }
    Ok(format!("\"{exe}\" agent-headers {} --port {port}", check_name(name)?))
}

fn server_json(origin: &str, helper: &str) -> String {
    json!({ "type": "http", "url": format!("{origin}/mcp"), "headersHelper": helper }).to_string()
}

/// La unica peticion en espera con ese codigo.
fn find_request<'a>(pending: &'a Value, code: &str) -> Result<&'a Value> {
    let mut matches = pending["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["code"].as_str().is_some_and(|c| c.eq_ignore_ascii_case(code.trim())));
    match (matches.next(), matches.next()) {
        (Some(request), None) => Ok(request),
        (None, _) => bail!("no request is waiting with code '{code}' (see `tylluan-cli agents pending`)"),
        _ => bail!("two requests share code '{code}': reject them and ask the agent to join again"),
    }
}

async fn body_of(response: reqwest::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

fn api_error(what: &str, status: u16, body: &Value) -> anyhow::Error {
    let detail = body["message"].as_str().or_else(|| body["error"].as_str()).unwrap_or("no detail");
    anyhow::anyhow!("{what} failed (HTTP {status}): {}", printable(detail))
}

/// El codigo va dentro de una orden que el operador copia: solo hexadecimal.
fn check_code(code: &str) -> Result<&str> {
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("the kernel sent an invalid code");
    }
    Ok(code)
}

/// Pide el alta, muestra el codigo y espera la decision. Devuelve el token.
async fn enrol(origin: &str, client_name: &str, card_name: &str, poll: Duration) -> Result<String> {
    let http = local_client()?;
    let response = http
        .post(format!("{origin}/api/v1/acl/enroll"))
        .json(&json!({ "client_name": client_name, "card_name": card_name }))
        .send()
        .await
        .with_context(|| format!("cannot reach the kernel at {origin}: is Tylluan running?"))?;
    let (status, request) = body_of(response).await;
    if status != 202 {
        return Err(api_error("enrolment request", status, &request));
    }
    let code = check_code(request["code"].as_str().unwrap_or(""))?;
    let expires = request["expires_in_secs"].as_u64().unwrap_or(600).min(600);
    let target = if origin == "http://127.0.0.1:47004" { String::new() } else { format!(" --url {origin}") };
    println!("Enrolment requested as '{card_name}'. Code: {code}");
    println!("Ask the operator to run, in their own terminal, within {} minutes:", expires / 60);
    println!("    tylluan-cli agents approve {code}{target}");
    println!("(it gets memory and every guild; use --role reader or --role invitado to limit it)");
    println!("Waiting...");

    let claim = json!({ "request_id": request["request_id"], "claim_secret": request["claim_secret"] });
    wait_for_token(&http, origin, &claim, Duration::from_secs(expires), poll).await
}

/// 429 (limite por IP), 5xx (la aprobacion se conserva) y cortes: seguir.
async fn wait_for_token(http: &reqwest::Client, origin: &str, claim: &Value, expires: Duration, poll: Duration) -> Result<String> {
    let deadline = Instant::now() + expires;
    let mut last = String::from("no answer");
    while Instant::now() < deadline {
        tokio::time::sleep(poll).await;
        let Ok(response) = http.post(format!("{origin}/api/v1/acl/enroll/claim")).json(claim).send().await else {
            continue;
        };
        let (status, body) = body_of(response).await;
        match status {
            200 => {
                let token = body["token"].as_str().context("approved, but no token arrived: ask the operator to revoke this agent, then join again")?;
                println!(
                    "Approved as '{}' with role '{}'.",
                    printable(body["agent_id"].as_str().unwrap_or("?")),
                    printable(body["role"].as_str().unwrap_or("?"))
                );
                return Ok(token.to_string());
            }
            202 => {}
            409 if body["error"] == "claim_in_progress" => {}
            // La huella ya quedo escrita: reintentar anadiria otra credencial.
            500 if body["error"] == "saved_reload_failed" => {
                bail!("{}: ask the operator to revoke this agent and check tylluan.toml before joining again", api_error("enrolment", status, &body))
            }
            429 | 500..=599 => last = format!("HTTP {status}"),
            404 => bail!("{}: if this agent was already approved, ask the operator to revoke it before joining again", api_error("enrolment", status, &body)),
            _ => return Err(api_error("enrolment", status, &body)),
        }
    }
    bail!("nobody approved the request in time ({last}): run `tylluan-cli join` again")
}

/// Registra el servidor en Claude Code. El JSON va como argumento, a la vista:
/// Claude Code rechaza leerlo de stdin dentro de una sesion suya. Con
/// `claude.cmd` (instalacion por npm) `std` escapa los argumentos o falla.
fn register_in_claude(server_name: &str, config: &str) -> Result<()> {
    let launchers: &[&str] = if cfg!(windows) { &["claude", "claude.cmd"] } else { &["claude"] };
    for launcher in launchers {
        let status = std::process::Command::new(launcher)
            .args(["mcp", "add-json", "-s", "user", server_name, config])
            .status();
        match status {
            Ok(status) if status.success() => return Ok(()),
            Ok(_) => bail!("claude did not add '{server_name}' (see above). If it already exists: claude mcp remove {server_name} -s user, then run join again"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("cannot run claude"),
        }
    }
    bail!("claude was not found in PATH")
}

pub struct JoinOptions {
    pub name: String,
    pub client: String,
    pub url: String,
    pub server_name: String,
    pub print_only: bool,
}

pub async fn join(install_dir: &Path, options: JoinOptions) -> Result<()> {
    let (origin, port) = check_local_url(&options.url)?;
    check_name(&options.server_name)?;
    let path = token_path(install_dir, port, &options.name)?;
    let exe = std::env::current_exe().context("cannot locate tylluan-cli")?;
    let helper = helper_command(&exe.to_string_lossy(), &options.name, port)?;
    let config = server_json(&origin, &helper);

    create_private_dir(&agents_dir(install_dir))?;
    if path.exists() {
        read_token(&path)?;
        println!("'{}' already has a token ({}). Connecting it.", options.name, path.display());
    } else {
        std::fs::create_dir_all(path.parent().context("no parent")?)?;
        let slot = PendingToken::reserve(&path)?;
        let token = enrol(&origin, &options.client, &options.name, Duration::from_secs(3)).await?;
        slot.publish(&token).context("the token could not be saved: ask the operator to revoke this agent, then join again")?;
        println!("Token saved in {}", path.display());
    }

    if options.print_only {
        println!("MCP server configuration:\n{config}");
        return Ok(());
    }
    match register_in_claude(&options.server_name, &config) {
        Ok(()) => println!("Done. Open Claude Code and run /mcp: '{}' should be connected.", options.server_name),
        Err(e) => {
            println!("MCP server configuration, to add by hand:\n{config}");
            return Err(e);
        }
    }
    Ok(())
}

/// Lo que ejecuta `headersHelper`: solo JSON por stdout.
pub fn agent_headers(install_dir: &Path, port: u16, name: &str) -> Result<()> {
    let token = read_token(&token_path(install_dir, port, name)?)?;
    println!("{}", headers_json(&token));
    Ok(())
}

/// Aprobar es decision de una persona: se muestra quien entra y como que, y hay
/// que teclear su identidad en una terminal. No frena a un programa que se haga
/// pasar por terminal; si a un agente que solo quiere que se ejecute una orden.
pub fn confirm_in_terminal(agent_id: &str) -> Result<bool> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        bail!("approving needs a person at a terminal: run this command yourself");
    }
    print!("Type '{agent_id}' to approve: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(answer.trim() == agent_id)
}

/// Acciones del operador. `token` es el maestro (no hace falta con dev_mode).
pub async fn agents(
    url: &str,
    token: Option<String>,
    action: AgentsAction,
    confirm: impl FnOnce(&str) -> Result<bool>,
) -> Result<()> {
    let (origin, _) = check_local_url(url)?;
    let http = local_client()?;
    let authorised = |request: reqwest::RequestBuilder| match &token {
        Some(t) => request.bearer_auth(t),
        None => request,
    };
    let response = authorised(http.get(format!("{origin}/api/v1/acl/enroll/pending")))
        .send()
        .await
        .with_context(|| format!("cannot reach the kernel at {origin}: is Tylluan running?"))?;
    let (status, pending) = body_of(response).await;
    if status == 401 || status == 403 {
        bail!("this needs the operator token: set TYLLUAN_TOKEN or run it from the Tylluan folder");
    }
    if status != 200 {
        return Err(api_error("listing requests", status, &pending));
    }

    let (code, approve, role, agent_id) = match action {
        AgentsAction::Pending => {
            let requests = pending["requests"].as_array().cloned().unwrap_or_default();
            if requests.is_empty() {
                println!("No requests waiting.");
            }
            for r in requests {
                println!(
                    "code {}  name '{}'  client '{}'  waiting {}s",
                    printable(r["code"].as_str().unwrap_or("?")),
                    printable(r["card_name"].as_str().unwrap_or("-")),
                    printable(r["client_name"].as_str().unwrap_or("?")),
                    r["age_secs"].as_u64().unwrap_or(0),
                );
            }
            return Ok(());
        }
        AgentsAction::Approve { code, role, agent_id } => (code, true, role, agent_id),
        AgentsAction::Reject { code } => (code, false, String::new(), None),
    };

    let code = check_code(code.trim())?.to_string();
    let request = find_request(&pending, &code)?;
    let agent_id = agent_id
        .or_else(|| request["card_name"].as_str().map(str::to_string))
        .or_else(|| request["client_name"].as_str().map(str::to_string))
        .unwrap_or_default();
    if approve {
        check_name(&agent_id).context("choose another identity with --agent-id")?;
        check_name(&role)?;
        println!(
            "Request {code}: name '{}', client '{}', waiting {}s.\nIt will enter as '{agent_id}' with role '{role}'.",
            printable(request["card_name"].as_str().unwrap_or("-")),
            printable(request["client_name"].as_str().unwrap_or("?")),
            request["age_secs"].as_u64().unwrap_or(0),
        );
        if !confirm(&agent_id)? {
            bail!("not approved");
        }
    }
    let mut decision = json!({ "request_id": request["request_id"], "approve": approve });
    if approve {
        decision["agent_id"] = json!(agent_id);
        decision["role"] = json!(role);
    }
    let response = authorised(http.post(format!("{origin}/api/v1/acl/enroll/decide")).json(&decision))
        .send()
        .await?;
    let (status, body) = body_of(response).await;
    if status != 200 {
        return Err(api_error("the decision", status, &body));
    }
    if approve {
        println!("Approved '{agent_id}' as {role}.");
    } else {
        println!("Rejected.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Kernel falso: contesta en orden y apunta lo recibido.
    async fn fake(replies: Vec<(u16, Value)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    raw.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    if let Some((head, sent)) = text.split_once("\r\n\r\n") {
                        let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                        if sent.len() >= length || n == 0 {
                            log.lock().unwrap().push(text);
                            break;
                        }
                    }
                }
                let body = body.to_string();
                let reply = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (origin, seen)
    }

    const POLL: Duration = Duration::from_millis(5);

    /// Con limite: una espera que no termina es un fallo, no una prueba colgada.
    async fn enrol_soon(origin: &str) -> Result<String> {
        tokio::time::timeout(Duration::from_secs(5), enrol(origin, "claude-code", "claude", POLL)).await.expect("la espera no termina")
    }

    fn requested(code: &str) -> (u16, Value) {
        (202, json!({ "request_id": "r", "claim_secret": "s", "code": code, "expires_in_secs": 600 }))
    }

    #[tokio::test]
    async fn la_espera_aguanta_limite_y_fallos_pasajeros() {
        let (origin, seen) = fake(vec![
            requested("a1b2c3"),
            (202, json!({})),
            (429, json!({})),
            (500, json!({})),
            (409, json!({ "error": "claim_in_progress" })),
            (200, json!({ "token": "tk", "agent_id": "claude", "role": "reader" })),
        ])
        .await;
        assert_eq!(enrol_soon(&origin).await.unwrap(), "tk");
        assert_eq!(seen.lock().unwrap().len(), 6);
    }

    #[tokio::test]
    async fn la_espera_no_se_cuelga_con_una_negativa() {
        for negativa in [(409, "agent_id_taken"), (403, "rejected"), (404, "unknown_request"), (500, "saved_reload_failed")] {
            let (origin, _) = fake(vec![requested("a1b2c3"), (negativa.0, json!({ "error": negativa.1 }))]).await;
            let error = enrol_soon(&origin).await.unwrap_err().to_string();
            assert!(error.contains(negativa.1), "{error}");
        }
        let (origin, _) = fake(vec![requested("x; calc")]).await;
        let error = enrol_soon(&origin).await.unwrap_err().to_string();
        assert!(error.contains("invalid code"), "{error}");
    }

    fn waiting() -> (u16, Value) {
        (200, json!({ "requests": [{ "request_id": "r", "code": "a1b2c3", "card_name": "claude", "client_name": "claude-code" }] }))
    }

    fn approve(code: &str, agent_id: Option<&str>) -> AgentsAction {
        AgentsAction::Approve { code: code.into(), role: "reader".into(), agent_id: agent_id.map(Into::into) }
    }

    #[tokio::test]
    async fn sin_confirmacion_no_se_aprueba_nada() {
        // La decision tendria respuesta: solo la confirmacion la detiene.
        let (origin, seen) = fake(vec![waiting(), (200, json!({}))]).await;
        assert!(agents(&origin, None, approve("a1b2c3", None), |_| Ok(false)).await.is_err());
        assert_eq!(seen.lock().unwrap().len(), 1, "solo la consulta, ninguna decision");
    }

    #[tokio::test]
    async fn con_confirmacion_se_aprueba_esa_identidad() {
        let (origin, seen) = fake(vec![waiting(), (200, json!({}))]).await;
        agents(&origin, Some("op".into()), approve("A1B2C3", None), |id| Ok(id == "claude")).await.unwrap();
        let decision = seen.lock().unwrap()[1].clone();
        assert!(decision.starts_with("POST /api/v1/acl/enroll/decide"), "{decision}");
        assert!(decision.contains(r#""agent_id":"claude""#) && decision.contains(r#""role":"reader""#), "{decision}");
    }

    #[tokio::test]
    async fn no_se_concede_una_identidad_reservada() {
        let (origin, _) = fake(vec![waiting()]).await;
        assert!(agents(&origin, None, approve("a1b2c3", Some("system")), |_| Ok(true)).await.is_err());
    }

    #[test]
    fn nombre_no_puede_escapar_ni_inyectar() {
        for bueno in ["claude", "claude-alfa", "dsh_2"] {
            assert!(check_name(bueno).is_ok(), "{bueno}");
        }
        for malo in ["", "..", "../x", "a/b", r"a\b", "a b", "a.b", "a&calc", "a\"b", "-s", "Claude", "jose", "system", &"x".repeat(41)] {
            assert!(check_name(malo).is_err(), "{malo}");
        }
        assert_eq!(printable("a\u{1b}[2Jb\nc"), "a[2Jbc");
    }

    #[test]
    fn solo_kernel_local() {
        assert_eq!(check_local_url("http://127.0.0.1:47004/messages").unwrap(), ("http://127.0.0.1:47004".into(), 47004));
        assert_eq!(check_local_url("http://localhost:8080").unwrap(), ("http://127.0.0.1:8080".into(), 8080));
        assert_eq!(check_local_url("http://[::1]:47004").unwrap().0, "http://[::1]:47004");
        for fuera in [
            "http://192.168.1.10:47004",
            "https://tylluan.example.com",
            "http://127.0.0.1.example.com",
            "http://127.0.0.1@example.com",
            "http://user:pw@127.0.0.1:47004",
            "file:///tmp/x",
        ] {
            assert!(check_local_url(fuera).is_err(), "{fuera}");
        }
    }

    #[test]
    fn el_token_se_publica_una_vez_entero_y_por_kernel() {
        let dir = tempfile::tempdir().unwrap();
        create_private_dir(&agents_dir(dir.path())).unwrap();
        let path = token_path(dir.path(), 47004, "claude").unwrap();
        assert_ne!(path, token_path(dir.path(), 47009, "claude").unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        PendingToken::reserve(&path).unwrap().publish("primero").unwrap();
        assert!(PendingToken::reserve(&path).unwrap().publish("segundo").is_err(), "no se sobrescribe");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "sin temporales");
        assert_eq!(headers_json(&read_token(&path).unwrap()), r#"{"Authorization":"Bearer primero"}"#);
        std::fs::write(&path, "  ").unwrap();
        assert!(read_token(&path).is_err(), "vacio no es un token");
        #[cfg(windows)]
        {
            let listing = std::process::Command::new("icacls").arg(agents_dir(dir.path())).output().unwrap();
            let listing = String::from_utf8_lossy(&listing.stdout).to_string();
            assert!(!listing.contains("(I)"), "quedan permisos heredados: {listing}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(agents_dir(dir.path())).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn la_configuracion_no_lleva_el_token() {
        let exe = if cfg!(windows) { r"\\?\C:\Users\A B\bin\tylluan-cli.exe" } else { "/home/a b/bin/tylluan-cli" };
        let helper = helper_command(exe, "claude", 47004).unwrap();
        assert!(helper.starts_with('"') && helper.ends_with("\" agent-headers claude --port 47004"), "{helper}");
        assert!(!helper.contains(r"\\?\"));
        let config: Value = serde_json::from_str(&server_json("http://127.0.0.1:47004", &helper)).unwrap();
        assert_eq!(config["url"], "http://127.0.0.1:47004/mcp");
        assert_eq!(config["headersHelper"], helper.as_str());
        assert!(config.get("headers").is_none());
        assert!(helper_command("/a\"b/tylluan-cli", "claude", 47004).is_err());
        assert!(helper_command("/a$b/tylluan-cli", "claude", 47004).is_err());
    }

    #[test]
    fn se_aprueba_exactamente_la_peticion_del_codigo() {
        let pending = json!({ "requests": [
            { "request_id": "uno", "code": "a1b2c3" },
            { "request_id": "dos", "code": "ffffff" },
            { "request_id": "tres", "code": "ffffff" },
        ]});
        assert_eq!(find_request(&pending, " A1B2C3 ").unwrap()["request_id"], "uno");
        assert!(find_request(&pending, "000000").is_err());
        assert!(find_request(&pending, "ffffff").is_err(), "codigo repetido: no adivinar");
        assert!(find_request(&json!({}), "a1b2c3").is_err());
    }
}
