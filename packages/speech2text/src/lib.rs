//! Configurable Speech-to-Text plugin (`packages/speech2text`): typed config,
//! Omnibox UI bundle for Web Speech streaming dictation + MediaRecorder fallback,
//! and a host-agnostic [`TranscribeBackend`] contract (`OssTranscribeBackend` for
//! OSS `imp`, extensible by downstream embeds).

use base64::Engine as _;
use impromptu_core::{lock_or_recover, Context, Plugin};
use impromptu_core::pkg::runtime::{is_loopback_host, opt_trimmed, parse_config_str, ConfigFormat};
use impromptu_core::redact::redact_secrets;
use impromptu_core::plugin::{
    resolve_named_plugin_group,
    ConfigReloadParams,
    ConfigReloadResult,
    GroupConfigEntry,
    HelloParams,
    PluginBuilder,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;

fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        let default_path = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("impromptu/config.toml");
        default_path.exists().then_some(default_path)
    })
}

fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw).map_err(|err| {
        for prefix in ["invalid TOML: ", "invalid JSON5: "] {
            if let Some(rest) = err.strip_prefix(prefix) {
                let kind = prefix.trim_end_matches(": ");
                return format!("{kind} in {}: {rest}", path.display());
            }
        }
        if err == "config root must be a table/object" {
            return format!("config root in {} must be a table/object", path.display());
        }
        format!("{}: {err}", path.display())
    })
}

pub mod server;

pub use server::{
    speech2text_service_descriptor, speech2text_service_descriptor_commit_op,
    speech2text_service_descriptor_node, BearerVerifier, ServiceAuthMode, ServiceDescriptor,
    ServiceExposure, Speech2TextServer, Speech2TextServerBuilder, Speech2TextServerConfig,
    Speech2TextServerHandle, StaticBearerVerifier, SPEECH_SERVICE_CAPABILITY, SPEECH_SERVICE_ID,
    SPEECH_SERVICE_SLUG,
};

pub const PLUGIN_NAME: &str = "speech2text";
pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const MAX_AUDIO_BYTES: usize = 2 * 1024 * 1024;
pub const MIN_DURATION_SECS: u64 = 5;
pub const MAX_DURATION_SECS: u64 = 300;
pub const DEFAULT_DURATION_SECS: u64 = 60;
pub const MAX_TRANSCRIPT_CHARS: usize = 8_192;
pub const MAX_CONCURRENT_TRANSCRIBES: usize = 2;
pub const MAX_TRANSCRIBES_PER_MINUTE: usize = 6;
pub const RATE_LIMIT_WINDOW_SECS: u64 = 60;
pub const DEFAULT_GEMINI_TRANSCRIBE_MODEL: &str = "gemini-2.5-flash";
pub const DEFAULT_OPENAI_TRANSCRIBE_MODEL: &str = "whisper-1";
pub const ALLOWED_AUDIO_MIMES: &[&str] = &[
    "audio/webm",
    "audio/mp4",
    "audio/ogg",
    "audio/wav",
    "audio/x-wav",
    "audio/mpeg",
];

const DEFAULT_GEMINI_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const DEFAULT_OPENAI_ENDPOINT: &str = "https://api.openai.com/v1/audio/transcriptions";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptionProvider {
    #[default]
    Auto,
    WebSpeech,
    Gemini,
    Openai,
    Server,
}

impl TranscriptionProvider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::WebSpeech => "web_speech",
            Self::Gemini => "gemini",
            Self::Openai => "openai",
            Self::Server => "server",
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn default_duration_secs() -> u64 {
    DEFAULT_DURATION_SECS
}

/// Typed `[plugins.speech2text]` configuration, 1:1 with `plugin.toml` `[groups.config_schema]`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Speech2TextConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub provider: TranscriptionProvider,
    #[serde(default)]
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default = "default_true")]
    pub continuous: bool,
    #[serde(default = "default_true")]
    pub interim_results: bool,
    #[serde(default = "default_duration_secs")]
    pub max_duration_secs: u64,
}

impl fmt::Debug for Speech2TextConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Speech2TextConfig")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("language", &self.language)
            .field("model", &self.model)
            .field("endpoint", &self.endpoint)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("continuous", &self.continuous)
            .field("interim_results", &self.interim_results)
            .field("max_duration_secs", &self.max_duration_secs)
            .finish()
    }
}

impl Default for Speech2TextConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: TranscriptionProvider::Auto,
            language: String::new(),
            model: None,
            endpoint: None,
            api_key_env: None,
            api_key: None,
            continuous: true,
            interim_results: true,
            max_duration_secs: DEFAULT_DURATION_SECS,
        }
    }
}

impl Speech2TextConfig {
    pub fn validate(&mut self) -> Result<(), String> {
        self.language = self.language.trim().to_string();
        self.model = opt_trimmed(self.model.as_deref());
        self.endpoint = opt_trimmed(self.endpoint.as_deref());
        self.api_key_env = opt_trimmed(self.api_key_env.as_deref());
        self.api_key = opt_trimmed(self.api_key.as_deref());
        if !(MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&self.max_duration_secs) {
            return Err(format!(
                "plugins.speech2text.max_duration_secs must be in {MIN_DURATION_SECS}..={MAX_DURATION_SECS}, got {}",
                self.max_duration_secs
            ));
        }
        if let Some(ref ep) = self.endpoint {
            let _ = validate_endpoint_url(ep)?;
        }
        if self
            .language
            .bytes()
            .any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
        {
            return Err("plugins.speech2text.language contains invalid control characters".into());
        }
        if let Some(ref mdl) = self.model {
            if mdl.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0')) {
                return Err("plugins.speech2text.model contains invalid control characters".into());
            }
        }
        Ok(())
    }

    pub fn from_json_value(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let Some(obj) = value.as_object() else {
            return Err("[plugins.speech2text] configuration must be an object".into());
        };
        if obj.is_empty() {
            return Ok(Self::default());
        }
        let mut cfg: Self = serde_json::from_value(value.clone())
            .map_err(|e| format!("invalid [plugins.speech2text] config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn from_root_json(root: &Value) -> Result<Self, String> {
        let entry =
            resolve_named_plugin_group(root.as_object(), "agent", PLUGIN_NAME, true, None, None)?;
        if !entry.enabled {
            return Ok(Self {
                enabled: false,
                ..Self::default()
            });
        }
        if !entry.config.is_null() {
            return Self::from_json_value(&entry.config);
        }
        Ok(Self::default())
    }

    pub fn load_from_path(cfg_path: Option<&Path>) -> Result<Self, String> {
        let resolved = match cfg_path {
            Some(p) => Some(resolve_config_path(Some(p)).unwrap_or_else(|| p.to_path_buf())),
            None => resolve_config_path(None),
        };
        let Some(path) = resolved else {
            return Ok(Self::default());
        };
        if !path.exists() {
            return Ok(Self::default());
        }
        let root = load_config_json(&path)?;
        Self::from_root_json(&root)
    }

    pub fn resolved_api_key(&self, fallback_envs: &[&str]) -> Option<String> {
        if let Some(ref k) = self.api_key {
            if !k.trim().is_empty() {
                return Some(k.trim().to_string());
            }
        }
        if let Some(ref var) = self.api_key_env {
            if let Ok(val) = std::env::var(var.trim()) {
                if !val.trim().is_empty() {
                    return Some(val.trim().to_string());
                }
            }
        }
        for var in fallback_envs {
            if let Ok(val) = std::env::var(var) {
                if !val.trim().is_empty() {
                    return Some(val.trim().to_string());
                }
            }
        }
        None
    }
}

pub fn validate_endpoint_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0')) {
        return Err("transcription endpoint URL must be a non-empty valid URL".into());
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid transcription endpoint URL: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("transcription endpoint URL must not embed credentials".into());
    }
    let host = url.host_str().unwrap_or("");
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback_host(host) => Ok(url),
        other => Err(format!(
            "transcription endpoint scheme '{other}' rejected (require https:// or loopback http://)"
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPayload {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

impl AudioPayload {
    pub fn validate(
        raw_content_type: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<Self, TranscribeError> {
        if bytes.is_empty() {
            return Err(TranscribeError::BadRequest("empty audio payload".into()));
        }
        if bytes.len() > MAX_AUDIO_BYTES {
            return Err(TranscribeError::PayloadTooLarge(format!(
                "audio payload {} bytes exceeds {} byte limit",
                bytes.len(),
                MAX_AUDIO_BYTES
            )));
        }
        let mime = normalize_audio_mime(raw_content_type)?;
        Ok(Self {
            mime_type: mime,
            bytes,
        })
    }
}

pub fn normalize_audio_mime(raw: Option<&str>) -> Result<String, TranscribeError> {
    let base = raw
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if base.is_empty() {
        return Err(TranscribeError::UnsupportedMediaType(
            "missing audio Content-Type header".into(),
        ));
    }
    if !ALLOWED_AUDIO_MIMES.contains(&base.as_str()) {
        return Err(TranscribeError::UnsupportedMediaType(format!(
            "unsupported audio Content-Type '{base}'; expected one of {}",
            ALLOWED_AUDIO_MIMES.join(", ")
        )));
    }
    Ok(base)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscribeStatus {
    pub enabled: bool,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub max_bytes: usize,
    pub max_duration_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscribeResponse {
    pub text: String,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscribeError {
    Disabled,
    NotConfigured(String),
    BadRequest(String),
    PayloadTooLarge(String),
    UnsupportedMediaType(String),
    RateLimited(String),
    Upstream(String),
}

impl fmt::Display for TranscribeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => write!(f, "speech2text is disabled"),
            Self::NotConfigured(m) => write!(f, "{m}"),
            Self::BadRequest(m) => write!(f, "{m}"),
            Self::PayloadTooLarge(m) => write!(f, "{m}"),
            Self::UnsupportedMediaType(m) => write!(f, "{m}"),
            Self::RateLimited(m) => write!(f, "{m}"),
            Self::Upstream(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for TranscribeError {}

#[async_trait::async_trait]
pub trait TranscribeBackend: Send + Sync {
    async fn status(&self, config: &Speech2TextConfig) -> TranscribeStatus;
    async fn transcribe(
        &self,
        config: &Speech2TextConfig,
        audio: AudioPayload,
    ) -> Result<TranscribeResponse, TranscribeError>;
}

#[derive(Debug, Default, Clone)]
pub struct OssTranscribeBackend;

impl OssTranscribeBackend {
    fn resolve_server_route(&self, config: &Speech2TextConfig) -> Option<TranscriptionProvider> {
        if !config.enabled {
            return None;
        }
        match config.provider {
            TranscriptionProvider::WebSpeech => None,
            TranscriptionProvider::Gemini => (config
                .resolved_api_key(&["GEMINI_API_KEY", "GOOGLE_API_KEY"])
                .is_some()
                || config.endpoint.is_some())
            .then_some(TranscriptionProvider::Gemini),
            TranscriptionProvider::Openai => {
                (config.resolved_api_key(&["OPENAI_API_KEY"]).is_some()
                    || config.endpoint.is_some())
                .then_some(TranscriptionProvider::Openai)
            }
            TranscriptionProvider::Server => config
                .endpoint
                .is_some()
                .then_some(TranscriptionProvider::Server),
            TranscriptionProvider::Auto => {
                if config.endpoint.is_some() {
                    Some(TranscriptionProvider::Server)
                } else if config
                    .resolved_api_key(&["GEMINI_API_KEY", "GOOGLE_API_KEY"])
                    .is_some()
                {
                    Some(TranscriptionProvider::Gemini)
                } else if config.resolved_api_key(&["OPENAI_API_KEY"]).is_some() {
                    Some(TranscriptionProvider::Openai)
                } else {
                    None
                }
            }
        }
    }
}

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(45))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

pub fn validate_model_segment(raw: &str) -> Result<&str, TranscribeError> {
    let trimmed = raw.trim().trim_start_matches("models/");
    if trimmed.is_empty()
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(TranscribeError::BadRequest(format!(
            "invalid speech2text model name '{raw}'"
        )));
    }
    Ok(trimmed)
}

pub fn normalize_transcript(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("[no speech]") {
        return String::new();
    }
    if trimmed.chars().count() > MAX_TRANSCRIPT_CHARS {
        trimmed.chars().take(MAX_TRANSCRIPT_CHARS).collect()
    } else {
        trimmed.to_string()
    }
}

pub fn extract_gemini_transcript(v: &Value) -> String {
    let joined = v
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|p| !p.get("thought").and_then(Value::as_bool).unwrap_or(false))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    normalize_transcript(&joined)
}

#[async_trait::async_trait]
impl TranscribeBackend for OssTranscribeBackend {
    async fn status(&self, config: &Speech2TextConfig) -> TranscribeStatus {
        let resolved = self.resolve_server_route(config);
        let model = match resolved {
            Some(TranscriptionProvider::Gemini) => Some(
                config
                    .model
                    .clone()
                    .unwrap_or_else(|| DEFAULT_GEMINI_TRANSCRIBE_MODEL.to_string()),
            ),
            Some(TranscriptionProvider::Openai) => Some(
                config
                    .model
                    .clone()
                    .unwrap_or_else(|| DEFAULT_OPENAI_TRANSCRIBE_MODEL.to_string()),
            ),
            Some(TranscriptionProvider::Server) => config.model.clone(),
            _ => config.model.clone(),
        };
        TranscribeStatus {
            enabled: resolved.is_some(),
            provider: resolved.map_or_else(|| "none".into(), |p| p.as_str().to_string()),
            model,
            max_bytes: MAX_AUDIO_BYTES,
            max_duration_secs: config.max_duration_secs,
        }
    }

    async fn transcribe(
        &self,
        config: &Speech2TextConfig,
        audio: AudioPayload,
    ) -> Result<TranscribeResponse, TranscribeError> {
        if !config.enabled {
            return Err(TranscribeError::Disabled);
        }
        let route = self.resolve_server_route(config).ok_or_else(|| {
            TranscribeError::NotConfigured(
                "server speech-to-text is not configured (set plugins.speech2text.endpoint or API key)"
                    .into(),
            )
        })?;
        match route {
            TranscriptionProvider::Gemini => transcribe_gemini(config, audio).await,
            TranscriptionProvider::Openai => transcribe_openai(config, audio).await,
            TranscriptionProvider::Server => transcribe_http_server(config, audio).await,
            TranscriptionProvider::WebSpeech | TranscriptionProvider::Auto => Err(
                TranscribeError::NotConfigured("server speech-to-text unavailable".into()),
            ),
        }
    }
}

async fn transcribe_gemini(
    config: &Speech2TextConfig,
    audio: AudioPayload,
) -> Result<TranscribeResponse, TranscribeError> {
    let model = config
        .model
        .as_deref()
        .unwrap_or(DEFAULT_GEMINI_TRANSCRIBE_MODEL);
    let url = match config.endpoint.as_deref() {
        Some(ep) => validate_endpoint_url(ep).map_err(TranscribeError::BadRequest)?,
        None => {
            let clean_model = validate_model_segment(model)?;
            validate_endpoint_url(&format!(
                "{DEFAULT_GEMINI_BASE}/{clean_model}:generateContent"
            ))
            .map_err(TranscribeError::BadRequest)?
        }
    };
    let key = if config.endpoint.is_none() {
        config.resolved_api_key(&["GEMINI_API_KEY", "GOOGLE_API_KEY"])
    } else {
        config.resolved_api_key(&[])
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(&audio.bytes);
    let lang_clause = if config.language.is_empty() {
        String::new()
    } else {
        format!(" The primary spoken language is {}.", config.language)
    };
    let prompt = format!(
        "Transcribe the spoken audio verbatim with accurate punctuation and capitalization. If there is no intelligible speech, output exactly [no speech]. Output only the transcript text.{lang_clause}"
    );
    let body = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": prompt },
                { "inline_data": { "mime_type": audio.mime_type, "data": encoded } }
            ]
        }],
        "generationConfig": {
            "temperature": 0.0,
            "maxOutputTokens": 2048
        }
    });
    let mut req = http_client().post(url).json(&body);
    if let Some(ref k) = key {
        req = req.header("x-goog-api-key", k);
    }
    let resp = req.send().await.map_err(|e| {
        TranscribeError::Upstream(format!(
            "gemini transcription request failed: {}",
            redact_secrets(&e.to_string())
        ))
    })?;
    let status = resp.status();
    let raw_text = resp.text().await.map_err(|e| {
        TranscribeError::Upstream(format!("reading gemini transcription response failed: {e}"))
    })?;
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&raw_text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| {
                let s = raw_text.trim();
                if s.is_empty() {
                    "upstream transcription failed".into()
                } else {
                    s.chars().take(256).collect()
                }
            });
        return Err(TranscribeError::Upstream(format!(
            "gemini transcription HTTP {status}: {}",
            redact_secrets(&msg)
        )));
    }
    let payload: Value = serde_json::from_str(&raw_text).map_err(|e| {
        TranscribeError::Upstream(format!("invalid gemini transcription JSON: {e}"))
    })?;
    let text = extract_gemini_transcript(&payload);
    Ok(TranscribeResponse {
        text,
        provider: "gemini".into(),
        model: Some(model.to_string()),
    })
}

fn audio_ext_for_mime(mime: &str) -> &'static str {
    if mime.contains("wav") {
        "wav"
    } else if mime.contains("ogg") {
        "ogg"
    } else if mime.contains("mpeg") || mime.contains("mp3") {
        "mp3"
    } else if mime.contains("mp4") || mime.contains("m4a") {
        "m4a"
    } else {
        "webm"
    }
}

fn build_openai_multipart(
    boundary: &str,
    model: &str,
    language: &str,
    audio: &AudioPayload,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(audio.bytes.len() + 512);
    let ext = audio_ext_for_mime(&audio.mime_type);
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\n");
    out.extend_from_slice(model.as_bytes());
    out.extend_from_slice(b"\r\n");

    if !language.is_empty() {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        out.extend_from_slice(b"Content-Disposition: form-data; name=\"language\"\r\n\r\n");
        out.extend_from_slice(language.as_bytes());
        out.extend_from_slice(b"\r\n");
    }

    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"audio.{ext}\"\r\nContent-Type: {}\r\n\r\n",
            audio.mime_type
        )
        .as_bytes(),
    );
    out.extend_from_slice(&audio.bytes);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

fn unique_multipart_boundary(model: &str, language: &str, bytes: &[u8]) -> String {
    use std::hash::{BuildHasher, Hasher};
    let seed = {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(bytes.len());
        h.finish()
    };
    for n in 0u64.. {
        let tok = seed.wrapping_add(n);
        let cand = format!("----ImpromptuS2TBoundary{tok:016x}");
        let needle = cand.as_bytes();
        let in_bytes = bytes.windows(needle.len()).any(|w| w == needle);
        if !in_bytes && !model.contains(&cand) && !language.contains(&cand) {
            return cand;
        }
    }
    unreachable!()
}

fn openai_language_tag(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .split(['-', '_'])
        .next()
        .map(str::trim)
        .unwrap_or("")
}

async fn transcribe_openai(
    config: &Speech2TextConfig,
    audio: AudioPayload,
) -> Result<TranscribeResponse, TranscribeError> {
    let model = config
        .model
        .as_deref()
        .unwrap_or(DEFAULT_OPENAI_TRANSCRIBE_MODEL);
    let url = validate_endpoint_url(
        config
            .endpoint
            .as_deref()
            .unwrap_or(DEFAULT_OPENAI_ENDPOINT),
    )
    .map_err(TranscribeError::BadRequest)?;
    let key = if config.endpoint.is_none() {
        config.resolved_api_key(&["OPENAI_API_KEY"])
    } else {
        config.resolved_api_key(&[])
    };
    let lang = openai_language_tag(&config.language);
    let boundary = unique_multipart_boundary(model, lang, &audio.bytes);
    let body = build_openai_multipart(&boundary, model, lang, &audio);
    let mut req = http_client()
        .post(url)
        .header(
            CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    if let Some(ref k) = key {
        req = req.header(AUTHORIZATION, format!("Bearer {k}"));
    }
    let resp = req.send().await.map_err(|e| {
        TranscribeError::Upstream(format!(
            "openai transcription request failed: {}",
            redact_secrets(&e.to_string())
        ))
    })?;
    let status = resp.status();
    let raw_text = resp.text().await.map_err(|e| {
        TranscribeError::Upstream(format!("reading openai transcription response failed: {e}"))
    })?;
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&raw_text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| {
                let s = raw_text.trim();
                if s.is_empty() {
                    "upstream transcription failed".into()
                } else {
                    s.chars().take(256).collect()
                }
            });
        return Err(TranscribeError::Upstream(format!(
            "openai transcription HTTP {status}: {}",
            redact_secrets(&msg)
        )));
    }
    let payload: Value = serde_json::from_str(&raw_text).map_err(|e| {
        TranscribeError::Upstream(format!("invalid openai transcription JSON: {e}"))
    })?;
    let text = normalize_transcript(payload.get("text").and_then(Value::as_str).unwrap_or(""));
    Ok(TranscribeResponse {
        text,
        provider: "openai".into(),
        model: Some(model.to_string()),
    })
}

async fn transcribe_http_server(
    config: &Speech2TextConfig,
    audio: AudioPayload,
) -> Result<TranscribeResponse, TranscribeError> {
    let ep = config.endpoint.as_deref().ok_or_else(|| {
        TranscribeError::NotConfigured("plugins.speech2text.endpoint is required".into())
    })?;
    let url = validate_endpoint_url(ep).map_err(TranscribeError::BadRequest)?;
    let mut req = http_client()
        .post(url)
        .header(CONTENT_TYPE, &audio.mime_type)
        .body(audio.bytes);
    if !config.language.is_empty() {
        req = req.header("x-speech-language", &config.language);
    }
    if let Some(ref model) = config.model {
        req = req.header("x-speech-model", model);
    }
    if let Some(k) = config.resolved_api_key(&[]) {
        req = req.header(AUTHORIZATION, format!("Bearer {k}"));
    }
    let resp = req.send().await.map_err(|e| {
        TranscribeError::Upstream(format!(
            "server transcription request failed: {}",
            redact_secrets(&e.to_string())
        ))
    })?;
    let status = resp.status();
    let raw_text = resp.text().await.map_err(|e| {
        TranscribeError::Upstream(format!("reading transcription response failed: {e}"))
    })?;
    if !status.is_success() {
        return Err(TranscribeError::Upstream(format!(
            "server transcription HTTP {status}: {}",
            redact_secrets(raw_text.trim())
        )));
    }
    let trimmed = raw_text.trim();
    let raw_out = serde_json::from_str::<Value>(trimmed)
        .ok()
        .and_then(|v| {
            v.get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| trimmed.to_string());
    let text = normalize_transcript(&raw_out);
    Ok(TranscribeResponse {
        text,
        provider: "server".into(),
        model: config.model.clone(),
    })
}

/// Host-injected service handle used by HTTP routes (`/api/transcribe`, `/api/transcribe/status`)
/// so OSS and downstream embeds share one thin contract.
#[derive(Clone)]
pub struct Speech2TextService {
    config: Arc<RwLock<Speech2TextConfig>>,
    backend: Arc<dyn TranscribeBackend>,
    concurrency: Arc<Semaphore>,
    recent_calls: Arc<Mutex<VecDeque<Instant>>>,
}

impl fmt::Debug for Speech2TextService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Speech2TextService")
            .field("config", &self.current_config())
            .finish()
    }
}

impl Default for Speech2TextService {
    fn default() -> Self {
        Self::new(Speech2TextConfig::default(), Arc::new(OssTranscribeBackend))
    }
}

impl Speech2TextService {
    pub fn new(config: Speech2TextConfig, backend: Arc<dyn TranscribeBackend>) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            backend,
            concurrency: Arc::new(Semaphore::new(MAX_CONCURRENT_TRANSCRIBES)),
            recent_calls: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn from_config_path(cfg_path: Option<&Path>, backend: Arc<dyn TranscribeBackend>) -> Self {
        let cfg = match Speech2TextConfig::load_from_path(cfg_path) {
            Ok(c) => c,
            Err(err) => {
                eprintln!(
                    "[speech2text] invalid config (failing closed): {}",
                    redact_secrets(&err)
                );
                Speech2TextConfig {
                    enabled: false,
                    ..Speech2TextConfig::default()
                }
            }
        };
        Self::new(cfg, backend)
    }

    pub fn current_config(&self) -> Speech2TextConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn update_config(&self, config: Speech2TextConfig) {
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = config;
    }

    pub async fn status(&self) -> TranscribeStatus {
        let cfg = self.current_config();
        self.backend.status(&cfg).await
    }

    fn acquire_rate_slot(&self) -> Result<(), TranscribeError> {
        let now = Instant::now();
        let window = Duration::from_secs(RATE_LIMIT_WINDOW_SECS);
        let mut q = lock_or_recover(&self.recent_calls);
        while let Some(&front) = q.front() {
            if now.duration_since(front) >= window {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= MAX_TRANSCRIBES_PER_MINUTE {
            return Err(TranscribeError::RateLimited(format!(
                "transcription rate limit exceeded (max {MAX_TRANSCRIBES_PER_MINUTE} per {RATE_LIMIT_WINDOW_SECS}s)"
            )));
        }
        q.push_back(now);
        Ok(())
    }

    pub async fn transcribe(
        &self,
        raw_content_type: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<TranscribeResponse, TranscribeError> {
        let cfg = self.current_config();
        if !cfg.enabled {
            return Err(TranscribeError::Disabled);
        }
        let payload = AudioPayload::validate(raw_content_type, bytes)?;
        let _permit = self.concurrency.try_acquire().map_err(|_| {
            TranscribeError::RateLimited(format!(
                "too many concurrent transcriptions (max {MAX_CONCURRENT_TRANSCRIBES})"
            ))
        })?;
        self.acquire_rate_slot()?;
        self.backend.transcribe(&cfg, payload).await
    }
}

/// First-party `Speech2Text` plugin (`packages/speech2text`).
#[derive(Debug, Clone, Default)]
pub struct Speech2Text {
    pub config: Speech2TextConfig,
}

impl Speech2Text {
    pub fn new(mut config: Speech2TextConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self { config })
    }
}

impl Plugin for Speech2Text {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let mut cfg = self.config.clone();
        cfg.validate()?;
        ctx.extensions.insert(cfg);
        Ok(())
    }
}

/// In-process and out-of-process `core::rpc` runtime for `packages/speech2text`.
#[derive(Debug, Clone)]
pub struct Speech2TextRuntime {
    enabled: Arc<Mutex<bool>>,
    config: Arc<Mutex<Speech2TextConfig>>,
    startup_err: Option<String>,
}

impl Default for Speech2TextRuntime {
    fn default() -> Self {
        Self {
            enabled: Arc::new(Mutex::new(true)),
            config: Arc::new(Mutex::new(Speech2TextConfig::default())),
            startup_err: None,
        }
    }
}

impl Speech2TextRuntime {
    pub fn new(mut config: Speech2TextConfig) -> Self {
        let startup_err = config.validate().err();
        Self {
            enabled: Arc::new(Mutex::new(config.enabled)),
            config: Arc::new(Mutex::new(config)),
            startup_err,
        }
    }

    pub fn from_config_path(cfg_path: Option<&Path>) -> Self {
        match Speech2TextConfig::load_from_path(cfg_path) {
            Ok(cfg) => Self::new(cfg),
            Err(err) => {
                eprintln!(
                    "[speech2text] runtime config load error (failing closed): {}",
                    redact_secrets(&err)
                );
                Self {
                    enabled: Arc::new(Mutex::new(false)),
                    config: Arc::new(Mutex::new(Speech2TextConfig {
                        enabled: false,
                        ..Speech2TextConfig::default()
                    })),
                    startup_err: Some(err),
                }
            }
        }
    }

    pub fn effective_config(&self) -> Speech2TextConfig {
        lock_or_recover(&self.config).clone()
    }

    pub fn is_enabled(&self) -> bool {
        *lock_or_recover(&self.enabled)
    }

    fn apply_config_candidate(
        &self,
        group_entry: Option<&GroupConfigEntry>,
        plugin_cfg: &Value,
        preserve_when_empty: bool,
    ) -> Result<bool, String> {
        let group_enabled = group_entry.is_none_or(|e| e.enabled);
        if !group_enabled {
            *lock_or_recover(&self.enabled) = false;
            return Ok(false);
        }
        let next = if let Some(entry) = group_entry.filter(|e| !e.config.is_null()) {
            Some(Speech2TextConfig::from_json_value(&entry.config)?)
        } else if plugin_cfg.as_object().is_some_and(|o| !o.is_empty()) {
            Some(Speech2TextConfig::from_json_value(plugin_cfg)?)
        } else if preserve_when_empty {
            None
        } else {
            Some(Speech2TextConfig::default())
        };
        let cfg_enabled = next
            .as_ref()
            .map_or_else(|| self.effective_config().enabled, |c| c.enabled);
        *lock_or_recover(&self.enabled) = cfg_enabled;
        if let Some(cfg) = next {
            *lock_or_recover(&self.config) = cfg;
        }
        Ok(cfg_enabled)
    }

    fn handle_hello(&self, params: &HelloParams) -> Result<bool, RpcError> {
        if let Some(ref err) = self.startup_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        self.apply_config_candidate(params.group_configs.get(PLUGIN_NAME), &params.config, true)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
    }

    fn handle_reload(&self, params: &ConfigReloadParams) -> Result<ConfigReloadResult, RpcError> {
        let enabled = self
            .apply_config_candidate(params.group_configs.get(PLUGIN_NAME), &params.config, false)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let active_groups = if enabled {
            vec![PLUGIN_NAME.to_string()]
        } else {
            Vec::new()
        };
        Ok(ConfigReloadResult {
            ok: true,
            active_groups,
            tools: Vec::new(),
            events: Vec::new(),
        })
    }
}

pub fn plugin_builder(runtime: Speech2TextRuntime) -> PluginBuilder {
    let rt_hello = runtime.clone();
    let rt_reload = runtime;
    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<Speech2TextConfig>()
        .on_hello(move |params, _reply, _slot| {
            let _ = rt_hello.handle_hello(&params)?;
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let rt = rt_reload.clone();
            async move { rt.handle_reload(&params) }
        })
}

pub async fn run_plugin_io<R, W>(
    reader: R,
    writer: W,
    runtime: Speech2TextRuntime,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder(runtime).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin_with_io<R, W>(
    cfg_path: Option<&Path>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io(
        reader,
        writer,
        Speech2TextRuntime::from_config_path(cfg_path),
    )
    .await
}

pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    plugin_builder(Speech2TextRuntime::from_config_path(cfg_path))
        .serve_stdio()
        .await
}
