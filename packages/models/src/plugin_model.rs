//! [`PluginModel`] adapter and [`OopModelRouter`] exposing out-of-process `[[models]]` plugins
//! as [`impromptu_core::agent::Model`].

use impromptu_core::agent::{
    rpc_error_to_model, ActiveModelSlot, ChunkSink, Message, Model, ModelCompleteParams,
    ModelCompleteResult, ModelReply, ModelRpcError, ReasoningEffort, StreamChunk,
    METHOD_MODEL_COMPLETE,
};
use impromptu_core::plugin::{EventParams, ExecPlugins, ModelDecl, METHOD_EVENT_HANDLE};
use impromptu_core::rpc::{RpcError, RpcPeer};
use impromptu_core::tool::glob_match;
use impromptu_core::{CancellationToken, RefFut};
use serde_json::{json, Value};
use std::any::Any;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

const DEFAULT_MODEL_TIMEOUT_MS: u64 = 120_000;

/// Opaque RPC peer handle backing a [`PluginModel`], optionally retaining a type-erased owning
/// process handle so the backing plugin lives at least as long as every cloned [`PluginModel`].
#[derive(Clone)]
pub struct PluginModelHandle {
    peer: RpcPeer,
    _keepalive: Option<Arc<dyn Any + Send + Sync>>,
}

impl PluginModelHandle {
    pub fn from_peer(peer: RpcPeer) -> Self {
        Self { peer, _keepalive: None }
    }

    pub fn with_keepalive(peer: RpcPeer, keepalive: Arc<dyn Any + Send + Sync>) -> Self {
        Self { peer, _keepalive: Some(keepalive) }
    }

    pub fn peer(&self) -> &RpcPeer {
        &self.peer
    }
}

/// [`impromptu_core::agent::Model`] backed by an out-of-process `plugin.toml` child process.
#[derive(Clone)]
pub struct PluginModel {
    plugin_name: String,
    model_name: String,
    handle: PluginModelHandle,
    timeout: Duration,
    stream: bool,
}

impl PluginModel {
    pub fn new(
        plugin_name: String,
        model_name: String,
        handle: PluginModelHandle,
        timeout_ms: Option<u64>,
    ) -> Self {
        Self {
            plugin_name,
            model_name,
            handle,
            timeout: Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_MODEL_TIMEOUT_MS).max(1)),
            stream: true,
        }
    }

    pub fn plugin_name(&self) -> &str {
        &self.plugin_name
    }

    pub fn model_name(&self) -> &str {
        &self.model_name
    }

    pub fn handle(&self) -> &PluginModelHandle {
        &self.handle
    }

    pub fn for_model(&self, model_name: impl Into<String>) -> Self {
        let mut cloned = self.clone();
        cloned.model_name = model_name.into();
        cloned
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.max(Duration::from_millis(1));
        self
    }

    pub fn with_stream(mut self, stream: bool) -> Self {
        self.stream = stream;
        self
    }

    async fn request_complete_raw(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[Value],
        effort: Option<ReasoningEffort>,
        cancel: Option<&CancellationToken>,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, RpcError> {
        let params = ModelCompleteParams {
            model: model.to_string(),
            messages: messages.to_vec(),
            tool_specs: tools.to_vec(),
            stream: self.stream,
            effort,
        };
        let (tx, mut rx) = mpsc::unbounded_channel::<StreamChunk>();
        let call_fut = self
            .handle
            .peer()
            .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &params,
                Some(self.timeout),
                cancel.cloned(),
                move |chunk| {
                    let _ = tx.send(chunk);
                    Ok(())
                },
            );
        let drain_fut = async {
            while let Some(chunk) = rx.recv().await {
                on_chunk(chunk);
            }
        };
        let (res, ()) = tokio::join!(call_fut, drain_fut);
        res.map(|r| r.reply)
    }

    pub async fn complete_detailed(
        &self,
        messages: &[Message],
        tools: &[Value],
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, (String, Option<Box<ModelReply>>)> {
        self.request_complete_raw(&self.model_name, messages, tools, None, None, on_chunk)
            .await
            .map_err(|e| {
                let (msg, reply) = rpc_error_to_model(e);
                (msg, reply.map(Box::new))
            })
    }

    pub async fn complete_typed(
        &self,
        messages: &[Message],
        tools: &[Value],
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, Box<ModelRpcError>> {
        self.complete_typed_with(&self.model_name, messages, tools, None, on_chunk).await
    }

    pub async fn complete_typed_with(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[Value],
        cancel: Option<&CancellationToken>,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, Box<ModelRpcError>> {
        self.complete_typed_with_effort(model, messages, tools, None, cancel, on_chunk).await
    }

    pub async fn complete_typed_with_effort(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[Value],
        effort: Option<ReasoningEffort>,
        cancel: Option<&CancellationToken>,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, Box<ModelRpcError>> {
        self.request_complete_raw(model, messages, tools, effort, cancel, on_chunk)
            .await
            .map_err(|e| Box::new(ModelRpcError::from_rpc_error(e)))
    }

    /// Runs a single streaming completion directly without requiring [`Model`] in scope.
    pub async fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        self.complete_detailed(messages, tools, on_chunk).await.map_err(|(e, _)| e)
    }
}

impl Model for PluginModel {
    fn complete<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        Box::pin(PluginModel::complete(self, messages, tools, on_chunk))
    }

    fn complete_cancellable<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        self.complete_with_effort(messages, tools, None, cancel, on_chunk)
    }

    fn complete_with_effort<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        effort: Option<ReasoningEffort>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        Box::pin(async move {
            self.request_complete_raw(
                &self.model_name,
                messages,
                tools,
                effort,
                Some(&cancel),
                on_chunk,
            )
            .await
            .map_err(|e| rpc_error_to_model(e).0)
        })
    }

    fn model_id(&self) -> Option<String> {
        (!self.model_name.trim().is_empty()).then(|| self.model_name.clone())
    }

    fn fork(&self) -> Option<Arc<dyn Model>> {
        Some(Arc::new(self.clone()))
    }
}

/// Builds [`PluginModel`] entries for all prepared `[[models]]` plugins inside `exec`.
pub fn exec_models(exec: &ExecPlugins) -> Vec<(String, ModelDecl, PluginModel)> {
    exec.model_handles()
        .into_iter()
        .map(|(plugin_name, decl, handle)| {
            let default_model = decl.models.first().cloned().unwrap_or_else(|| decl.name.clone());
            let peer = handle.peer().clone();
            let pm = PluginModel::new(
                plugin_name.clone(),
                default_model,
                PluginModelHandle::with_keepalive(peer, handle),
                decl.timeout_ms,
            );
            (plugin_name, decl, pm)
        })
        .collect()
}

/// Resolves the [`PluginModel`] matching `model_ref` inside `exec`.
pub fn exec_model_for(exec: &ExecPlugins, model_ref: &str) -> Option<PluginModel> {
    let trimmed = model_ref.trim();
    let (plugin_name, decl, handle) = exec.model_handle_for(trimmed)?;
    let peer = handle.peer().clone();
    Some(PluginModel::new(
        plugin_name,
        trimmed.to_string(),
        PluginModelHandle::with_keepalive(peer, handle),
        decl.timeout_ms,
    ))
}

fn model_decl_matches(decl: &ModelDecl, spec: &str) -> bool {
    let (scheme, bare) = spec
        .split_once(':')
        .or_else(|| spec.split_once('/'))
        .map_or((None, spec), |(s, r)| (Some(s.trim()), r.trim()));
    if let Some(sc) = scheme {
        if decl.schemes.iter().any(|s| s != "*" && s.eq_ignore_ascii_case(sc)) {
            return true;
        }
    }
    decl.models.iter().any(|pat| glob_match(pat, spec) || glob_match(pat, bare))
}

/// Pure-OOP router dispatching model completions across loaded `[[models]]` [`PluginModel`]s and
/// optionally forwarding configured metadata deltas via a plugin `delta_event` RPC on `delta_peer`.
#[derive(Clone, Default)]
pub struct OopModelRouter {
    pub default_model: Option<String>,
    pub active_model: Option<ActiveModelSlot>,
    pub entries: Vec<(String, ModelDecl, PluginModel)>,
    pub fallback_plugin: Option<String>,
    pub delta_peer: Option<RpcPeer>,
    pub delta_event: Option<String>,
    pub strip_meta_keys: Vec<String>,
}

impl OopModelRouter {
    fn is_fallback(&self, plugin_name: &str) -> bool {
        self.fallback_plugin.as_deref().is_some_and(|fb| fb == plugin_name)
    }

    fn decl_provider<'a>(pname: &'a str, decl: &'a ModelDecl) -> &'a str {
        let dn = decl.name.trim();
        if dn.is_empty() {
            pname
        } else {
            dn
        }
    }

    /// Returns `true` only for a fallback bundle's primary catch-all entry (e.g.
    /// `("models", ModelDecl { name: "models" })`), never for a concrete sibling provider group
    /// hosted inside the same bundle (e.g. `("models", ModelDecl { name: "gemini" })`).
    fn is_fallback_entry(&self, plugin_name: &str, decl: &ModelDecl) -> bool {
        let dname = decl.name.trim();
        self.is_fallback(plugin_name) && (dname.is_empty() || dname == plugin_name)
    }

    pub fn pick(&self, spec: Option<&str>) -> Option<(&str, PluginModel)> {
        let target = spec.map(str::trim).filter(|s| !s.is_empty());
        if let Some(t) = target {
            if let Some((pname, decl, pm)) = self
                .entries
                .iter()
                .filter(|(n, decl, _)| !self.is_fallback_entry(n, decl))
                .find(|(_, decl, _)| model_decl_matches(decl, t))
            {
                return Some((Self::decl_provider(pname, decl), pm.for_model(t)));
            }
            if let Some((pname, decl, pm)) = self
                .entries
                .iter()
                .find(|(n, decl, _)| self.is_fallback_entry(n, decl) && model_decl_matches(decl, t))
            {
                return Some((Self::decl_provider(pname, decl), pm.for_model(t)));
            }
            if let Some((pname, decl, pm)) = self
                .entries
                .iter()
                .find(|(n, decl, _)| self.is_fallback_entry(n, decl))
                .or_else(|| self.entries.iter().find(|(n, _, _)| self.is_fallback(n)))
            {
                return Some((Self::decl_provider(pname, decl), pm.for_model(t)));
            }
        }
        self.entries
            .iter()
            .find(|(n, decl, _)| self.is_fallback_entry(n, decl))
            .or_else(|| self.entries.iter().find(|(n, _, _)| self.is_fallback(n)))
            .or_else(|| self.entries.first())
            .map(|(pname, decl, pm)| {
                let chosen = match target {
                    Some(t) => pm.for_model(t),
                    None => pm.for_model(""),
                };
                (Self::decl_provider(pname, decl), chosen)
            })
    }

    async fn dispatch_catalog_delta(&self, payload: Value) {
        let (Some(ref peer), Some(ref kind)) = (&self.delta_peer, &self.delta_event) else {
            return;
        };
        let params = EventParams { kind: kind.clone(), payload, ..Default::default() };
        if let Ok(v) = serde_json::to_value(params) {
            let _ = peer.call(METHOD_EVENT_HANDLE, v, Some(Duration::from_secs(10)), None).await;
        }
    }

    /// Completes a single-shot request for an explicit `spec` (without mutating `active_model`).
    pub async fn complete_for_spec(
        &self,
        spec: Option<&str>,
        messages: &[Message],
        tools: &[Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<(String, String, ModelReply), String> {
        self.complete_for_spec_with_effort(spec, messages, tools, None, cancel, on_chunk).await
    }

    /// Effort-aware variant of [`Self::complete_for_spec`].
    pub async fn complete_for_spec_with_effort(
        &self,
        spec: Option<&str>,
        messages: &[Message],
        tools: &[Value],
        effort: Option<ReasoningEffort>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<(String, String, ModelReply), String> {
        let Some((provider, pm)) = self.pick(spec) else {
            return Err("no OOP model provider matched".into());
        };
        let provider_name = provider.to_string();
        let target = spec.unwrap_or(pm.model_name()).to_string();
        match pm
            .complete_typed_with_effort(&target, messages, tools, effort, Some(&cancel), on_chunk)
            .await
        {
            Ok(mut reply) => {
                let mut delta_meta = serde_json::Map::new();
                for k in &self.strip_meta_keys {
                    if let Some(v) = reply.meta.remove(k) {
                        delta_meta.insert(k.clone(), v);
                    }
                }
                if !delta_meta.is_empty() {
                    self.dispatch_catalog_delta(json!({
                        "provider": provider_name,
                        "target": target,
                        "meta": Value::Object(delta_meta),
                    }))
                    .await;
                }
                Ok((provider_name, target, reply))
            }
            Err(err) => {
                self.dispatch_catalog_delta(json!({
                    "provider": provider_name,
                    "target": target,
                    "error": err,
                }))
                .await;
                Err(err.message)
            }
        }
    }
}

impl Model for OopModelRouter {
    fn complete<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        self.complete_with_effort(messages, tools, None, CancellationToken::new(), on_chunk)
    }

    fn complete_cancellable<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        self.complete_with_effort(messages, tools, None, cancel, on_chunk)
    }

    fn complete_with_effort<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        effort: Option<ReasoningEffort>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        Box::pin(async move {
            let active = self.active_model.as_ref().and_then(ActiveModelSlot::get);
            let spec = active.as_deref().or(self.default_model.as_deref());
            self.complete_for_spec_with_effort(spec, messages, tools, effort, cancel, on_chunk)
                .await
                .map(|(_, _, reply)| reply)
        })
    }

    fn model_id(&self) -> Option<String> {
        self.active_model
            .as_ref()
            .and_then(ActiveModelSlot::get)
            .or_else(|| self.default_model.clone())
            .filter(|s| !s.trim().is_empty())
    }

    fn active_model_slot(&self) -> Option<ActiveModelSlot> {
        self.active_model.clone()
    }

    fn fork(&self) -> Option<Arc<dyn Model>> {
        let mut forked = self.clone();
        forked.active_model =
            self.active_model.as_ref().map(|slot| ActiveModelSlot::new(slot.get()));
        Some(Arc::new(forked))
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::plugin::EventHandleResult;
    use impromptu_core::rpc::{RpcChunkSink, RpcError, RpcRegistry};
    use tokio::io::BufReader;

    fn dummy_plugin_model(name: &str, schemes: &[&str]) -> (String, ModelDecl, PluginModel) {
        let (a, _b) = tokio::io::duplex(1024);
        let (ar, aw) = tokio::io::split(a);
        let peer = RpcPeer::spawn(BufReader::new(ar), aw, RpcRegistry::new());
        let handle = PluginModelHandle::from_peer(peer);
        let decl = ModelDecl {
            name: name.into(),
            schemes: schemes.iter().map(|s| (*s).to_string()).collect(),
            ..Default::default()
        };
        let pm = PluginModel::new(name.into(), name.into(), handle, Some(5_000));
        (name.into(), decl, pm)
    }

    #[tokio::test]
    async fn oop_model_router_pick_routing_and_fork() {
        let fb = dummy_plugin_model("models", &["openai", "echo"]);
        let gem = dummy_plugin_model("gemini", &["gemini"]);
        let router = OopModelRouter {
            default_model: None,
            active_model: None,
            entries: vec![fb.clone(), gem.clone()],
            fallback_plugin: Some("models".into()),
            delta_peer: None,
            delta_event: Some("catalog.delta".into()),
            strip_meta_keys: vec!["_plugin_usage".into()],
        };

        assert!(router.fork().is_some(), "OopModelRouter must support Model::fork");

        let (p_none, pm_none) = router.pick(None).expect("pick(None)");
        assert_eq!(p_none, "models");
        assert_eq!(pm_none.model_name(), "", "pick(None) must clear fallback plugin name");

        let (p_gem, pm_gem) = router.pick(Some("gemini:2.5-flash")).expect("pick(gemini)");
        assert_eq!(p_gem, "gemini");
        assert_eq!(pm_gem.model_name(), "gemini:2.5-flash");

        let (p_oai, pm_oai) = router.pick(Some("openai:gpt-4o")).expect("pick(openai)");
        assert_eq!(p_oai, "models");
        assert_eq!(pm_oai.model_name(), "openai:gpt-4o");

        let (p_unk, pm_unk) = router.pick(Some("custom-model")).expect("pick(unmatched)");
        assert_eq!(p_unk, "models");
        assert_eq!(pm_unk.model_name(), "custom-model");
    }

    #[tokio::test]
    async fn oop_model_router_complete_strips_meta_and_forwards_delta() {
        let seen_delta = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let seen_clone = seen_delta.clone();

        let (c_io, s_io) = tokio::io::duplex(16 * 1024);
        let (cr, cw) = tokio::io::split(c_io);
        let (sr, sw) = tokio::io::split(s_io);

        let mut srv_reg = RpcRegistry::new();
        srv_reg
            .register_rpc(METHOD_MODEL_COMPLETE, |p: ModelCompleteParams| async move {
                let mut meta = serde_json::Map::new();
                meta.insert("_plugin_usage".into(), json!({ "tokens_in": 7, "model": p.model }));
                meta.insert("keep_me".into(), json!("ok"));
                Ok(ModelCompleteResult {
                    reply: ModelReply { text: "hi".into(), meta, ..Default::default() },
                })
            })
            .unwrap();
        srv_reg
            .register_rpc(METHOD_EVENT_HANDLE, move |raw: Value| {
                let seen = seen_clone.clone();
                async move {
                    seen.lock().unwrap().push(raw);
                    Ok(EventHandleResult::default())
                }
            })
            .unwrap();
        let _srv = RpcPeer::spawn(BufReader::new(sr), sw, srv_reg);
        let client_peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        let handle = PluginModelHandle::from_peer(client_peer.clone());
        let decl =
            ModelDecl { name: "models".into(), schemes: vec!["echo".into()], ..Default::default() };
        let pm = PluginModel::new("models".into(), "models".into(), handle, Some(5_000));

        let router = OopModelRouter {
            default_model: None,
            active_model: None,
            entries: vec![("models".into(), decl, pm)],
            fallback_plugin: Some("models".into()),
            delta_peer: Some(client_peer),
            delta_event: Some("catalog.delta".into()),
            strip_meta_keys: vec!["_plugin_usage".into(), "catalog_delta".into()],
        };
        let mut noop = |_| {};
        let reply = router.complete(&[Message::user("hello")], &[], &mut noop).await.unwrap();
        assert_eq!(reply.text, "hi");
        assert!(!reply.meta.contains_key("_plugin_usage"));
        assert_eq!(reply.meta.get("keep_me"), Some(&json!("ok")));
        let deltas = seen_delta.lock().unwrap();
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0]["kind"], "catalog.delta");
        assert_eq!(deltas[0]["payload"]["meta"]["_plugin_usage"]["tokens_in"], 7);
        assert_eq!(deltas[0]["payload"]["meta"]["_plugin_usage"]["model"], "");
    }

    #[tokio::test]
    async fn oop_model_router_complete_cancellable_forwards_cancel_to_plugin() {
        let (cr, sw) = tokio::io::duplex(64 * 1024);
        let (sr, cw) = tokio::io::duplex(64 * 1024);
        let started = Arc::new(tokio::sync::Notify::new());
        let cancelled = Arc::new(tokio::sync::Notify::new());
        let started_c = started.clone();
        let cancelled_c = cancelled.clone();

        let mut srv_reg = RpcRegistry::new();
        srv_reg
            .register_stream(
                METHOD_MODEL_COMPLETE,
                move |_p: ModelCompleteParams,
                      _sink: RpcChunkSink<Value>,
                      cancel: CancellationToken| {
                    let s = started_c.clone();
                    let c = cancelled_c.clone();
                    async move {
                        s.notify_one();
                        cancel.cancelled().await;
                        c.notify_one();
                        Err::<ModelCompleteResult, _>(RpcError::new(-32800, "cancelled"))
                    }
                },
            )
            .unwrap();
        let _srv = RpcPeer::spawn(BufReader::new(sr), sw, srv_reg);
        let client_peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        let handle = PluginModelHandle::from_peer(client_peer);
        let decl =
            ModelDecl { name: "models".into(), schemes: vec!["echo".into()], ..Default::default() };
        let pm = PluginModel::new("models".into(), "models".into(), handle, Some(10_000));
        let router = OopModelRouter {
            default_model: Some("echo/slow".into()),
            active_model: None,
            entries: vec![("models".into(), decl, pm)],
            fallback_plugin: Some("models".into()),
            delta_peer: None,
            delta_event: None,
            strip_meta_keys: Vec::new(),
        };

        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        let task = tokio::spawn(async move {
            let mut noop = |_| {};
            router.complete_cancellable(&[Message::user("hi")], &[], cancel, &mut noop).await
        });
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("model/complete should start");
        cancel_trigger.cancel();
        tokio::time::timeout(Duration::from_secs(1), cancelled.notified())
            .await
            .expect("OopModelRouter::complete_cancellable must forward $/cancelRequest");
        let res = tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn oop_model_router_fork_isolates_child_and_parent_active_model_slots() {
        let fb = dummy_plugin_model("models", &["openai", "echo"]);
        let parent_slot = ActiveModelSlot::new(Some("parent-model".into()));
        let router = OopModelRouter {
            default_model: Some("fallback-model".into()),
            active_model: Some(parent_slot.clone()),
            entries: vec![fb],
            fallback_plugin: Some("models".into()),
            delta_peer: None,
            delta_event: None,
            strip_meta_keys: Vec::new(),
        };

        let parent_model: Arc<dyn Model> = Arc::new(router);
        let child_model = parent_model.fork().expect("forked child Model");
        let child_slot = child_model.active_model_slot().expect("child ActiveModelSlot");
        assert_eq!(child_model.model_id().as_deref(), Some("parent-model"));

        // Mutating child's ActiveModelSlot updates child's OopModelRouter without mutating parent.
        child_slot.set(Some("child-model".into()));
        assert_eq!(child_model.model_id().as_deref(), Some("child-model"));
        assert_eq!(parent_model.model_id().as_deref(), Some("parent-model"));

        // Mutating parent's ActiveModelSlot does not clobber child.
        parent_slot.set(Some("parent-model-2".into()));
        assert_eq!(parent_model.model_id().as_deref(), Some("parent-model-2"));
        assert_eq!(child_model.model_id().as_deref(), Some("child-model"));
    }

    #[tokio::test]
    async fn pick_does_not_demote_sibling_provider_in_fallback_bundle() {
        let fb_models = dummy_plugin_model("models", &["*"]);
        let (_, _, gemini_pm) = dummy_plugin_model("gemini", &["gemini"]);
        let bundled_gemini = (
            "models".to_string(),
            ModelDecl {
                name: "gemini".into(),
                schemes: vec!["gemini".into()],
                ..Default::default()
            },
            gemini_pm,
        );
        let (_, mut gw_decl, gw_pm) = dummy_plugin_model("gateway", &["gateway"]);
        gw_decl.models = vec!["gemini-*".into()];
        let gw = ("gateway".to_string(), gw_decl, gw_pm);

        let router = OopModelRouter {
            default_model: None,
            active_model: None,
            entries: vec![fb_models, bundled_gemini, gw],
            fallback_plugin: Some("models".into()),
            delta_peer: None,
            delta_event: None,
            strip_meta_keys: Vec::new(),
        };

        // Explicit `gemini:` / `gemini/` MUST route to the bundled `gemini` group in Pass 1 and
        // never be hijacked by a later non-fallback plugin whose `models` glob matches the bare id.
        assert_eq!(router.pick(Some("gemini:gemini-2.5-flash")).unwrap().0, "gemini");
        assert_eq!(router.pick(Some("gemini/gemini-2.5-flash")).unwrap().0, "gemini");
        assert_eq!(router.pick(Some("GEMINI:gemini-2.5-flash")).unwrap().0, "gemini");
        // Explicit `gateway:` and bare `gemini-*` still route to `gateway`, while `models` remains
        // the catch-all fallback for unmatched and default requests.
        assert_eq!(router.pick(Some("gateway:gemini-2.5-flash")).unwrap().0, "gateway");
        assert_eq!(router.pick(Some("gemini-2.5-flash")).unwrap().0, "gateway");
        assert_eq!(router.pick(Some("echo")).unwrap().0, "models");
        assert_eq!(router.pick(None).unwrap().0, "models");
    }

    #[tokio::test]
    async fn plugin_model_handle_retains_keepalive_across_clones_and_streams_chunks() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicBool::new(false));
        let owner: Arc<dyn Any + Send + Sync> = Arc::new(DropFlag(dropped.clone()));

        let (cr, sw) = tokio::io::duplex(16 * 1024);
        let (sr, cw) = tokio::io::duplex(16 * 1024);
        let mut srv_reg = RpcRegistry::new();
        srv_reg
            .register_stream(
                METHOD_MODEL_COMPLETE,
                |_p: ModelCompleteParams,
                 sink: RpcChunkSink<StreamChunk>,
                 _cancel: CancellationToken| async move {
                    sink.send(StreamChunk::Text("a".into())).await?;
                    sink.send(StreamChunk::Text("b".into())).await?;
                    Ok(ModelCompleteResult {
                        reply: ModelReply { text: "ab".into(), ..Default::default() },
                    })
                },
            )
            .unwrap();
        let _srv = RpcPeer::spawn(BufReader::new(sr), sw, srv_reg);
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        let pm = PluginModel::new(
            "models".into(),
            "echo".into(),
            PluginModelHandle::with_keepalive(peer, owner),
            Some(5_000),
        );
        let cloned = pm.for_model("echo/v2");
        let _ = cloned.handle().peer().clone();
        drop(pm);
        assert!(!dropped.load(Ordering::SeqCst), "keepalive must survive while clones live");

        let mut chunks = Vec::new();
        let reply = cloned
            .complete(&[Message::user("hi")], &[], &mut |c| {
                if let StreamChunk::Text(t) = c {
                    chunks.push(t);
                }
            })
            .await
            .unwrap();
        assert_eq!(reply.text, "ab");
        assert_eq!(chunks, vec!["a".to_string(), "b".to_string()]);

        drop(cloned);
        assert!(dropped.load(Ordering::SeqCst), "keepalive must drop with last PluginModel");
    }
}
