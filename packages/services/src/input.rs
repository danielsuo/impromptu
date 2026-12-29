//! Mid-turn human/host input gating (`get_input` tool, terminal parser, and TTY stdin driver).

use crate::policy::DoorConfirmFn;
use impromptu_core::{Context, Func, Input, Output};
use impromptu_core::rpc::validate_json_schema;
use impromptu_core::agent::model::{light_turn_snapshot, register_turn_tool};
use impromptu_core::agent::Part;
use impromptu_core::tool::{DoorClass, FuncToolExt, OutputTurnExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::io::{BufRead, IsTerminal, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const NO_TTY: &str = "get_input requires a terminal or host InputHandler";

pub use impromptu_core::err_if;

fn check_mime(mime: &str, star: bool) -> Result<(), String> {
    let ok = |x: &str| {
        !x.is_empty()
            && x.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b) || (star && b == b'*'))
    };
    let err = format!("invalid MIME type '{mime}'");
    let (k, s) = mime.trim().split_once('/').ok_or_else(|| err.clone())?;
    err_if(!ok(k) || s.contains('/') || !ok(s), err)
}

fn is_valid_base64(raw: &str) -> bool {
    let b = raw.as_bytes();
    if b.is_empty() || !b.len().is_multiple_of(4) {
        return false;
    }
    let pad = if b.ends_with(b"==") {
        2
    } else if b.ends_with(b"=") {
        1
    } else {
        0
    };
    let body = &b[..b.len() - pad];
    body.iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'/')
}

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputRequest {
    pub prompt: String,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub accept_media: Option<Vec<String>>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputResponse {
    pub value: Value,
    #[serde(default)]
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StoreInputToolArgs {
    /// Optional Store attachment alias (defaults to the active turn's origin Store).
    #[serde(default)]
    store: Option<String>,
    prompt: String,
    #[serde(default)]
    input_schema: Option<Value>,
    #[serde(default)]
    accept_media: Option<Vec<String>>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

type InputFut = Pin<Box<dyn Future<Output = Result<InputResponse, String>> + Send>>;
pub type InputHandler = Arc<dyn Fn(InputRequest) -> InputFut + Send + Sync>;
type ContextInputHandler =
    Arc<dyn Fn(InputRequest, Option<String>, Option<Arc<Context>>) -> InputFut + Send + Sync>;

pub fn parse_terminal_input_line(line: &str, schema: Option<&Value>) -> Result<Value, String> {
    let t = line.trim();
    let ty = schema.and_then(|s| s["type"].as_str()).map(str::to_ascii_uppercase);
    let non_str = ty.is_none()
        && schema
            .and_then(|s| s["enum"].as_array())
            .is_some_and(|a| a.iter().any(|v| !v.is_string()));
    let parsed = match (ty.as_deref(), t.to_ascii_lowercase().as_str()) {
        (Some("BOOLEAN"), "true" | "yes" | "y" | "1") => Value::Bool(true),
        (Some("BOOLEAN"), "false" | "no" | "n" | "0") => Value::Bool(false),
        (Some("INTEGER" | "NUMBER" | "OBJECT" | "ARRAY" | "NULL" | "BOOLEAN"), _) => {
            serde_json::from_str(t).map_err(|e| e.to_string())?
        }
        _ if non_str => serde_json::from_str(t).map_err(|e| e.to_string())?,
        _ => Value::String(t.into()),
    };
    if let Some(s) = schema {
        validate_json_schema(s, &parsed)?;
    }
    Ok(parsed)
}

fn validate_part(part: &Part) -> Result<(), String> {
    match part {
        Part::Text { .. } => Ok(()),
        Part::InlineData { mime_type, data_base64 } => {
            check_mime(mime_type, false)?;
            err_if(
                !is_valid_base64(data_base64.trim()),
                "invalid base64 payload in Part::InlineData",
            )
        }
        Part::FileUri { mime_type, uri } => {
            check_mime(mime_type, false)?;
            let u = uri.trim();
            err_if(
                u.is_empty() || u.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
                format!("invalid file URI '{uri}'"),
            )
        }
    }
}

fn read_tty_prompt_line(prompt: &str) -> Result<String, String> {
    if std::io::stdin().is_terminal() {
        let _ = (write!(std::io::stderr(), "\n[get_input] {prompt}: "), std::io::stderr().flush());
        let mut line = String::new();
        err_if(
            std::io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())? == 0,
            "EOF",
        )?;
        return Ok(line);
    }
    #[cfg(unix)]
    {
        let tty_in = std::fs::File::open("/dev/tty").map_err(|_| NO_TTY.to_string())?;
        if !tty_in.is_terminal() {
            return Err(NO_TTY.into());
        }
        if let Ok(mut tty_out) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
            let _ = (write!(tty_out, "\n[get_input] {prompt}: "), tty_out.flush());
        }
        let mut line = String::new();
        err_if(
            std::io::BufReader::new(tty_in).read_line(&mut line).map_err(|e| e.to_string())? == 0,
            "EOF",
        )?;
        Ok(line)
    }
    #[cfg(not(unix))]
    Err(NO_TTY.into())
}

fn has_interactive_tty() -> bool {
    if std::io::stdin().is_terminal() {
        return true;
    }
    #[cfg(unix)]
    {
        std::fs::File::open("/dev/tty").map(|f| f.is_terminal()).unwrap_or(false)
    }
    #[cfg(not(unix))]
    false
}

pub async fn run_get_input(
    req: InputRequest,
    inp: Input,
    handler: Option<InputHandler>,
) -> Result<Output, String> {
    let dl = req.timeout_ms.unwrap_or(300_000);
    err_if(req.prompt.trim().is_empty(), "get_input invalid prompt: must not be empty")?;
    err_if(
        req.input_schema.as_ref().is_some_and(|s| !s.is_object()),
        "get_input invalid input_schema: must be an object",
    )?;
    err_if(
        req.accept_media.as_deref().unwrap_or(&[]).iter().any(|m| check_mime(m, true).is_err()),
        "get_input invalid accept_media MIME",
    )?;
    err_if(dl == 0, "get_input invalid timeout_ms: must be > 0")?;
    let schema = req.input_schema.clone();
    let fut: InputFut = match handler {
        Some(h) => h(req),
        None if !has_interactive_tty() => return Err(NO_TTY.into()),
        None => Box::pin(run_blocking(move || {
            let line = read_tty_prompt_line(&req.prompt)?;
            Ok(InputResponse {
                value: parse_terminal_input_line(&line, req.input_schema.as_ref())?,
                parts: vec![],
            })
        })),
    };
    let cancel = inp.ctx().map(|c| c.cancel.clone()).unwrap_or_default();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(dl);
    let resp = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("cancelled".into()),
        _ = tokio::time::sleep_until(deadline) => return Err("deadline exceeded".into()),
        res = fut => res?,
    };
    resp.parts.iter().try_for_each(validate_part)?;
    if let Some(ref s) = schema {
        validate_json_schema(s, &resp.value)?;
    }
    let text = serde_json::to_string(&resp).map_err(|e| e.to_string())?;
    let parts = resp
        .parts
        .into_iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(Output::text(text).with_parts(parts))
}

/// Interactive/host input tool configuration (`get_input`).
#[derive(Clone, Default)]
pub struct GetInput {
    handler: Option<InputHandler>,
    ctx_handler: Option<ContextInputHandler>,
    store_backed: bool,
    cancel: Option<CancellationToken>,
    aod_wait_timeout: Option<Duration>,
}

impl GetInput {
    pub fn new(handler: InputHandler) -> Self {
        Self {
            handler: Some(handler),
            ..Self::default()
        }
    }
    pub fn terminal() -> Self {
        Self::default()
    }
    pub fn handler<F, Fut>(f: F) -> Self
    where
        F: Fn(InputRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<InputResponse, String>> + Send + 'static,
    {
        Self::new(Arc::new(move |req| Box::pin(f(req))))
    }
    pub fn reject_headless() -> Self {
        Self::handler(|_| async { Err(NO_TTY.into()) })
    }
    pub fn from_env() -> Self {
        let headless = std::env::var("IMP_HEADLESS")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"));
        if headless {
            Self::reject_headless()
        } else {
            Self::default()
        }
    }
    pub(crate) fn with_store_backed(mut self, cancel: Option<CancellationToken>) -> Self {
        self.store_backed = true;
        self.cancel = cancel;
        self
    }
    pub(crate) fn with_context_handler<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(InputRequest, Option<String>, Option<Arc<Context>>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<InputResponse, String>> + Send + 'static,
    {
        self.ctx_handler = Some(Arc::new(move |req, store, ctx| Box::pin(f(req, store, ctx))));
        self
    }
    /// Returns `true` when this [`GetInput`] is backed by a `Store` inbox bridge.
    pub fn is_store_backed(&self) -> bool {
        self.store_backed
    }
    pub(crate) fn cancel_token(&self) -> Option<&CancellationToken> {
        self.cancel.as_ref()
    }
    /// Overrides the bounded in-turn wait timeout used by Store-backed `request_tool_access`.
    pub fn with_aod_wait_timeout(mut self, timeout: Duration) -> Self {
        self.aod_wait_timeout = Some(timeout);
        self
    }
    /// Returns the configured Store-backed `request_tool_access` wait timeout override, if any.
    pub fn aod_wait_timeout(&self) -> Option<Duration> {
        self.aod_wait_timeout
    }
    pub fn input_handler(&self) -> Option<InputHandler> {
        self.handler.clone()
    }
    pub fn tool(&self) -> Func {
        fn build_get_input_func<T, F, Fut>(f: F) -> Func
        where
            T: JsonSchema + serde::de::DeserializeOwned + Send + 'static,
            F: Fn(T, Input) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<Output, String>> + Send + 'static,
        {
            Func::tool_typed_with_door("get_input", "Request human input.", DoorClass::Read, f)
        }
        if let Some(ch) = self.ctx_handler.clone() {
            return build_get_input_func(move |args: StoreInputToolArgs, inp| {
                let ch = ch.clone();
                let store = args.store;
                let ctx_snap = inp.ctx().map(|c| light_turn_snapshot(c, &c.cancel));
                let req = InputRequest {
                    prompt: args.prompt,
                    input_schema: args.input_schema,
                    accept_media: args.accept_media,
                    timeout_ms: args.timeout_ms,
                };
                let wrapped: InputHandler =
                    Arc::new(move |r| ch(r, store.clone(), ctx_snap.clone()));
                run_get_input(req, inp, Some(wrapped))
            });
        }
        let h = self.handler.clone();
        build_get_input_func(move |req: InputRequest, inp| run_get_input(req, inp, h.clone()))
    }
    /// Builds a [`DoorConfirmFn`] that prompts the human via this [`GetInput`] handler
    /// before executing a [`DoorClass::OneWay`] tool.
    pub fn into_door_confirm(&self) -> DoorConfirmFn {
        let h = self.handler.clone();
        Arc::new(move |tc, door| {
            let h = h.clone();
            let tool = tc.name.clone();
            let args = tc.args.clone();
            Box::pin(async move {
                let Some(ref handler) = h else {
                    return Err(format!(
                        "one-way door tool '{tool}' requires interactive confirmation"
                    ));
                };
                let req = InputRequest {
                    prompt: format!(
                        "Confirm {} action '{tool}' with args {args}?",
                        door.as_str()
                    ),
                    input_schema: Some(serde_json::json!({"type": "boolean"})),
                    accept_media: None,
                    timeout_ms: None,
                };
                let resp = handler(req).await?;
                if resp.value.as_bool() == Some(true) {
                    Ok(())
                } else {
                    Err(format!("one-way door tool '{tool}' declined by human"))
                }
            })
        })
    }
    pub fn register(&self, ctx: &mut Context) {
        register_turn_tool(ctx, self.tool());
    }
}
