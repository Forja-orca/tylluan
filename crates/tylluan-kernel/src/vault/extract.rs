//! 2bis.4: de cualquier tipo de fichero a texto indexable.
//!
//! Texto, código y datos se leen aquí. PDF, imagen, audio y vídeo los lee un
//! proceso Python (`extract.py`) con lo que la instalación ya tenga; si falta
//! algo, el fichero queda indexado por nombre y fecha y se dice qué falta.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// Bytes de texto que se indexan por fichero.
pub const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
/// Tamaño máximo de un fichero que se manda a un extractor.
const MAX_MEDIA_BYTES: u64 = 512 * 1024 * 1024;
const MEDIA_TIMEOUT: Duration = Duration::from_secs(600);
const SCRIPT: &str = include_str!("extract.py");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Code,
    Data,
    Pdf,
    Image,
    Audio,
    Video,
    Other,
}

impl Kind {
    pub fn of(name: &str) -> Kind {
        let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
        match ext.as_str() {
            "md" | "markdown" | "txt" | "rst" | "org" | "adoc" | "log" | "tex" => Kind::Text,
            "rs" | "py" | "js" | "jsx" | "ts" | "tsx" | "go" | "c" | "h" | "cpp" | "hpp" | "java"
            | "kt" | "cs" | "rb" | "php" | "swift" | "sh" | "ps1" | "bat" | "sql" | "html"
            | "css" | "scss" | "vue" | "svelte" | "lua" | "r" | "scala" | "zig" => Kind::Code,
            "json" | "jsonl" | "yaml" | "yml" | "toml" | "csv" | "tsv" | "xml" | "ini" | "cfg" => Kind::Data,
            "pdf" => Kind::Pdf,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tiff" => Kind::Image,
            "mp3" | "wav" | "ogg" | "m4a" | "flac" | "aac" | "opus" => Kind::Audio,
            "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" => Kind::Video,
            _ => Kind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Code => "code",
            Kind::Data => "data",
            Kind::Pdf => "pdf",
            Kind::Image => "image",
            Kind::Audio => "audio",
            Kind::Video => "video",
            Kind::Other => "other",
        }
    }

    /// Necesita un extractor externo (y su texto se guarda en el índice,
    /// porque no se puede recalcular en cada lectura).
    pub fn is_media(self) -> bool {
        matches!(self, Kind::Pdf | Kind::Image | Kind::Audio | Kind::Video)
    }
}

/// Resultado de extraer un fichero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Extracted {
    Text(String),
    /// Se indexa nombre y fecha; la cadena dice por qué.
    NameOnly(String),
}

pub trait Extractor: Send + Sync {
    fn media(&self, path: &Path, kind: Kind) -> Extracted;
}

/// Texto plano desde disco. `None` si es binario.
pub fn read_text(path: &Path) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    std::fs::File::open(path)?.take(MAX_TEXT_BYTES).read_to_end(&mut buf)?;
    // UTF-16 con BOM: habitual en ficheros creados con PowerShell.
    if buf.starts_with(&[0xFF, 0xFE]) || buf.starts_with(&[0xFE, 0xFF]) {
        let le = buf[0] == 0xFF;
        let units: Vec<u16> = buf[2..]
            .chunks_exact(2)
            .map(|p| if le { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) })
            .collect();
        return Ok(Some(String::from_utf16_lossy(&units)));
    }
    if buf.contains(&0) {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// El extractor de producción.
pub struct PythonExtractor {
    pub python: String,
    /// Raíz de la instalación (donde está `guilds/`), si se encontró.
    pub install_root: Option<PathBuf>,
    pub models_dir: PathBuf,
}

impl PythonExtractor {
    pub async fn detect() -> Self {
        let python = crate::registry::guild_process::find_python()
            .await
            .unwrap_or_else(|_| "python".to_string());
        Self {
            python,
            install_root: find_install_root(),
            models_dir: crate::config::models_dir_absolute(),
        }
    }

    fn run(&self, path: &Path, kind: Kind) -> anyhow::Result<Extracted> {
        let mut out = tempfile_path();
        let file = std::fs::File::create(&out)?;
        let mut command = std::process::Command::new(&self.python);
        command
            .args(["-I", "-X", "utf8", "-c", SCRIPT, kind.label()])
            .arg(path)
            .arg(self.install_root.as_deref().unwrap_or(Path::new("")))
            .arg(&self.models_dir)
            // `-c` mete el cwd en sys.path: que no sea una carpeta del operador.
            .current_dir(std::env::temp_dir())
            .env_remove("TYLLUAN_GUILD_TOKEN")
            .env("TYLLUAN_MODELS_DIR", &self.models_dir)
            .env("HF_HUB_OFFLINE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(file))
            .stderr(Stdio::null());
        let child = command.spawn();
        let result = child.map_err(anyhow::Error::from).and_then(|mut child| {
            let start = std::time::Instant::now();
            loop {
                if child.try_wait()?.is_some() {
                    break;
                }
                if start.elapsed() > MEDIA_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!("el extractor superó {} s", MEDIA_TIMEOUT.as_secs());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            parse_reply(&std::fs::read_to_string(&out)?)
        });
        let _ = std::fs::remove_file(&out);
        out.clear();
        result
    }
}

impl Extractor for PythonExtractor {
    fn media(&self, path: &Path, kind: Kind) -> Extracted {
        if std::fs::metadata(path).map(|m| m.len() > MAX_MEDIA_BYTES).unwrap_or(false) {
            return Extracted::NameOnly("fichero demasiado grande para extraer".into());
        }
        self.run(path, kind)
            .unwrap_or_else(|e| Extracted::NameOnly(format!("extractor no disponible: {e}")))
    }
}

fn tempfile_path() -> PathBuf {
    std::env::temp_dir().join(format!("tylluan-vault-{}.json", uuid::Uuid::new_v4().simple()))
}

pub fn parse_reply(out: &str) -> anyhow::Result<Extracted> {
    let line = out.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
    let value: serde_json::Value = serde_json::from_str(line)
        .map_err(|_| anyhow::anyhow!("el extractor no respondió (¿hay Python instalado?)"))?;
    if let Some(text) = value.get("text").and_then(|v| v.as_str()) {
        return Ok(Extracted::Text(text.to_string()));
    }
    let missing = value.get("missing").and_then(|v| v.as_str()).unwrap_or("sin detalle");
    Ok(Extracted::NameOnly(missing.to_string()))
}

fn find_install_root() -> Option<PathBuf> {
    let mut starts: Vec<PathBuf> = Vec::new();
    starts.extend(std::env::var_os("TYLLUAN_ROOT").map(PathBuf::from));
    starts.extend(std::env::current_dir().ok());
    starts.extend(std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)));
    starts.iter().find_map(|start| {
        start
            .ancestors()
            .take(4)
            .find(|dir| dir.join("guilds/core/vision.py").is_file())
            .map(Path::to_path_buf)
    })
}
