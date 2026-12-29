//! Standalone `impromptu-shell` NDJSON plugin entrypoint.
//!
//! Wires a read-only `core::rpc` Unix-socket `ToolAuthorizer` for single-store standalone OOP
//! invocations (preserving `IMP_STORE_SOCKET`, `IMP_STORE_AUTH_TOKEN`, `IMP_STORE_ADMIN_TOKEN`,
//! and `<socket>.token` sidecar auth without depending on the Store crate). Multi-store turns
//! carrying `trusted["turn_store"]` or `trusted["stores"]` fail closed here; full multi-store
//! routing is supplied by the host's in-process `StoreNetAuthorizer`.

use impromptu_core::plugin::maybe_handle_build_info_flag;
use impromptu_shell::{run_stdio_plugin_with_authorizer, NetAuthorizerFactory};
use std::path::PathBuf;

fn parse_config_cli_arg<I: IntoIterator<Item = String>>(args: I) -> Option<PathBuf> {
    let mut take_next = false;
    for arg in args.into_iter().skip(1) {
        if take_next {
            return Some(PathBuf::from(arg));
        }
        if arg == "--config" {
            take_next = true;
        } else if let Some(rest) = arg.strip_prefix("--config=").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

#[cfg(unix)]
mod unix_rpc {
    use impromptu_core::pkg::runtime::opt_trimmed;
    use impromptu_core::plugin::{
        HelloParams, HelloReply, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_core::state::{
        epoch_now_ms, is_human_principal, Filter, OrderBy, RowData, StoreRead, StoreReadResult,
        TableQuery,
    };
    use impromptu_core::tool::{
        evaluate_net_grants, net_grant_principal_keys, parse_net_scope_pattern, ContextToolExt,
        DefaultTaintAuthorizer, DoorClass, NetAccessRequest, NetGrant, NetGrantDecision,
        NetGrantEffect, ToolAuthState, ToolAuthorizer, ToolInvocation,
    };
    use impromptu_core::{lock_or_recover, Context, RefFut};
    use impromptu_shell::net_access::{net_deny_matches_target, net_grant_covers_target};
    use serde::{Deserialize, Serialize};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::BufReader;

    const STORE_SOCKET_ENV: &str = "IMP_STORE_SOCKET";
    const STORE_BACKEND_ENV_TARGET: &str = "IMP_STORE_TARGET";

    const STORE_AUTH_TOKEN_ENV: &str = "IMP_STORE_AUTH_TOKEN";
    const STORE_ADMIN_TOKEN_ENV: &str = "IMP_STORE_ADMIN_TOKEN";
    const METHOD_STORE_OPEN: &str = "store/open";
    const METHOD_STORE_READ: &str = "store/read";
    const TOOL_GRANTS_TABLE: &str = "tool_grants";
    const DEFAULT_SCOPE_ALIAS: &str = "default";
    const RPC_TIMEOUT: Duration = Duration::from_millis(4_000);
    const RPC_READ_BUF_BYTES: usize = 64 * 1024;

    #[derive(Serialize)]
    struct StoreOpenReq {
        target: String,
        read_only: bool,
    }

    #[derive(Deserialize)]
    struct StoreOpenResp {
        store_id: String,
    }

    #[derive(Serialize)]
    struct StoreReadReq {
        store_id: String,
        req: StoreRead,
    }

    fn is_memory_target(raw: &str) -> bool {
        matches!(raw.trim().to_ascii_lowercase().as_str(), "memory" | "memory://" | ":memory:")
    }

    fn is_noop_target(raw: &str) -> bool {
        matches!(raw.trim().to_ascii_lowercase().as_str(), "noop" | "noop://" | ":noop:")
    }

    fn is_local_read_only_target(raw: &str) -> bool {
        let t = raw.trim();
        is_memory_target(t) || t.starts_with("sqlite://") || !t.contains("://")
    }

    fn fnv1a_64(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash
    }

    fn discover_socket_for_target(target: &str) -> Option<PathBuf> {
        if is_memory_target(target) || is_noop_target(target) {
            return None;
        }
        let path_str = target.strip_prefix("sqlite://").unwrap_or(target);
        if path_str.is_empty() || path_str.contains("://") {
            return None;
        }
        let db_path = Path::new(path_str);
        let abs = match (db_path.parent(), db_path.file_name()) {
            (Some(parent), Some(name)) => {
                let dir = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
                std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()).join(name)
            }
            _ => db_path.to_path_buf(),
        };
        let abs_str = abs.to_string_lossy();
        let direct = PathBuf::from(format!("{abs_str}.sock"));
        let sock = if direct.as_os_str().len() <= 96 {
            direct
        } else {
            let hash = fnv1a_64(abs_str.as_bytes());
            std::env::temp_dir().join(format!("imp-store-{hash:016x}.sock"))
        };
        sock.exists().then_some(sock)
    }

    fn normalize_hex_32(raw: &str) -> Option<String> {
        let t = raw.trim();
        (t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())).then(|| t.to_ascii_lowercase())
    }

    fn resolve_unix_auth_token(socket_path: &Path) -> Option<String> {
        if let Some(tok) = std::env::var(STORE_AUTH_TOKEN_ENV)
            .ok()
            .and_then(|s| opt_trimmed(Some(&s)))
        {
            return Some(tok);
        }
        if let Some(admin) =
            std::env::var(STORE_ADMIN_TOKEN_ENV).ok().and_then(|s| normalize_hex_32(&s))
        {
            return Some(admin);
        }
        let mut sidecar = socket_path.as_os_str().to_os_string();
        sidecar.push(".token");
        std::fs::read_to_string(PathBuf::from(sidecar))
            .ok()
            .and_then(|raw| normalize_hex_32(&raw))
    }

    fn decode_net_grant_row(row: &RowData, now_ms: i64) -> Result<Option<NetGrant>, String> {
        if row.get_bool_lenient("revoked")? {
            return Ok(None);
        }
        let expires_at = if row.columns.contains_key("expires_at") {
            row.get::<Option<i64>>("expires_at")?
        } else {
            None
        };
        if expires_at.is_some_and(|exp| exp <= now_ms) {
            return Ok(None);
        }
        let scope: String = row.get("scope")?;
        let Some(pattern) = parse_net_scope_pattern(&scope) else {
            return Ok(None);
        };
        let id: String = row.get("id")?;
        if id.trim().is_empty() {
            return Err("tool_grants row has empty id".into());
        }
        let effect_raw: String = row.get("effect")?;
        let effect = match effect_raw.trim().to_ascii_lowercase().as_str() {
            "allow" => NetGrantEffect::Allow,
            "deny" => NetGrantEffect::Deny,
            other => return Err(format!("invalid tool_grants effect '{other}'")),
        };
        if effect == NetGrantEffect::Allow {
            let granted_by: String = row.get("granted_by")?;
            if !is_human_principal(&granted_by) {
                return Ok(None);
            }
        }
        let one_shot = if row.columns.contains_key("one_shot") {
            row.get_bool_lenient("one_shot")?
        } else {
            false
        };
        let created_at: i64 = row.get("created_at")?;
        Ok(Some(NetGrant {
            id,
            pattern: pattern.to_string(),
            effect,
            one_shot,
            created_at,
        }))
    }

    struct OwnedPeer(RpcPeer);

    impl Drop for OwnedPeer {
        fn drop(&mut self) {
            self.0.close();
        }
    }

    #[derive(Clone)]
    struct CachedSession {
        peer: Arc<OwnedPeer>,
        store_id: String,
    }

    #[derive(Clone)]
    pub(super) struct UnixRpcNetAuthorizer {
        store_socket: Option<PathBuf>,
        store_target: Option<String>,
        session: Arc<tokio::sync::Mutex<Option<CachedSession>>>,
        consumed_one_shot_grants: Arc<Mutex<BTreeMap<String, BTreeSet<String>>>>,
    }

    impl UnixRpcNetAuthorizer {
        pub(super) fn from_host_and_env(
            host_store_target: Option<&str>,
            env: &BTreeMap<String, String>,
        ) -> Self {
            let env_trimmed = |k: &str| {
                env.get(k)
                    .cloned()
                    .or_else(|| std::env::var(k).ok())
                    .and_then(|s| opt_trimmed(Some(&s)))
            };
            Self {
                store_socket: env_trimmed(STORE_SOCKET_ENV).map(PathBuf::from),
                store_target: opt_trimmed(host_store_target)
                    .or_else(|| env_trimmed(STORE_BACKEND_ENV_TARGET))
                    .or_else(|| env_trimmed("IMP_STORE_PATH")),
                session: Arc::default(),
                consumed_one_shot_grants: Arc::default(),
            }
        }

        async fn connect_session(&self) -> Result<Option<CachedSession>, String> {
            let Some(target) = self.store_target.as_deref() else {
                return Ok(None);
            };
            let sock = match &self.store_socket {
                Some(explicit) => explicit.clone(),
                None => match discover_socket_for_target(target) {
                    Some(found) => found,
                    None => return Ok(None),
                },
            };
            let stream = tokio::net::UnixStream::connect(&sock)
                .await
                .map_err(|e| format!("connect store socket '{}': {e}", sock.display()))?;
            let (r, w) = tokio::io::split(stream);
            let peer = Arc::new(OwnedPeer(RpcPeer::spawn(
                BufReader::with_capacity(RPC_READ_BUF_BYTES, r),
                w,
                RpcRegistry::new(),
            )));
            let hello: HelloReply = peer
                .0
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams {
                        rpc_version: CORE_PLUGIN_RPC_VERSION,
                        agent_id: "impromptu-shell-net-auth".into(),
                        auth_token: resolve_unix_auth_token(&sock),
                        ..Default::default()
                    },
                    Some(RPC_TIMEOUT),
                    None,
                )
                .await
                .map_err(|e| format!("store plugin hello failed: {e}"))?;
            if hello.rpc_version != CORE_PLUGIN_RPC_VERSION {
                return Err(format!(
                    "store plugin rpc_version mismatch: got {}, expected {CORE_PLUGIN_RPC_VERSION}",
                    hello.rpc_version
                ));
            }
            let opened: StoreOpenResp = peer
                .0
                .call_typed(
                    METHOD_STORE_OPEN,
                    &StoreOpenReq {
                        target: target.to_string(),
                        read_only: is_local_read_only_target(target),
                    },
                    Some(RPC_TIMEOUT),
                    None,
                )
                .await
                .map_err(|e| format!("store/open failed: {e}"))?;
            Ok(Some(CachedSession { peer, store_id: opened.store_id }))
        }

        async fn query_grants(&self, principal: &str) -> Result<Option<Vec<NetGrant>>, String> {
            let keys = net_grant_principal_keys(principal);
            if keys.is_empty() {
                return Ok(None);
            }
            let session = {
                let mut slot = self.session.lock().await;
                if let Some(existing) = slot.as_ref() {
                    existing.clone()
                } else {
                    let Some(opened) = self.connect_session().await? else {
                        return Ok(None);
                    };
                    *slot = Some(opened.clone());
                    opened
                }
            };
            let now_ms = epoch_now_ms();
            let mut seen = BTreeSet::new();
            let mut out = Vec::new();
            for key in keys {
                let query = TableQuery::new()
                    .filter(Filter::eq("revoked", false))
                    .filter(Filter::eq("principal", key))
                    .order_by(OrderBy::asc("created_at"));
                let res: Result<StoreReadResult, _> = session
                    .peer
                    .0
                    .call_typed(
                        METHOD_STORE_READ,
                        &StoreReadReq {
                            store_id: session.store_id.clone(),
                            req: StoreRead::TableQuery {
                                table: TOOL_GRANTS_TABLE.to_string(),
                                query,
                            },
                        },
                        Some(RPC_TIMEOUT),
                        None,
                    )
                    .await;
                let rows = match res {
                    Ok(StoreReadResult::TableRows(rows)) => rows,
                    Ok(_) => {
                        let mut guard = self.session.lock().await;
                        if guard.as_ref().is_some_and(|s| Arc::ptr_eq(&s.peer, &session.peer)) {
                            *guard = None;
                        }
                        return Err("unexpected store/read result".into());
                    }
                    Err(e) if e.message.contains("is not registered") => Vec::new(),
                    Err(e) => {
                        let mut guard = self.session.lock().await;
                        if guard.as_ref().is_some_and(|s| Arc::ptr_eq(&s.peer, &session.peer)) {
                            *guard = None;
                        }
                        return Err(e.to_string());
                    }
                };
                for row in &rows {
                    if let Some(grant) = decode_net_grant_row(row, now_ms)? {
                        if seen.insert(grant.id.clone()) {
                            out.push(grant);
                        }
                    }
                }
            }
            out.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
            Ok(Some(out))
        }
    }

    impl ToolAuthorizer for UnixRpcNetAuthorizer {
        fn filter_tool_names(
            &self,
            state: &ToolAuthState,
            doors: &BTreeMap<String, DoorClass>,
        ) -> Option<Vec<String>> {
            DefaultTaintAuthorizer.filter_tool_names(state, doors)
        }

        fn check_call<'a>(
            &'a self,
            state: &'a ToolAuthState,
            call: &'a ToolInvocation,
            door: DoorClass,
        ) -> RefFut<'a, Result<(), String>> {
            DefaultTaintAuthorizer.check_call(state, call, door)
        }

        fn check_net_access<'a>(
            &'a self,
            ctx: Option<&'a Context>,
            req: &'a NetAccessRequest,
        ) -> RefFut<'a, NetGrantDecision> {
            if req.hosts.is_empty() {
                let ambiguous = req.ambiguous;
                return Box::pin(async move {
                    NetGrantDecision { ambiguous, ..NetGrantDecision::default() }
                });
            }
            // Fail closed on multi-store turns rather than reading the primary socket.
            if let Some(c) = ctx {
                let trusted = c.trusted();
                if trusted.contains_key("turn_store") || trusted.contains_key("stores") {
                    let decision = NetGrantDecision::fail_closed(&req.hosts, req.ambiguous);
                    return Box::pin(async move { decision });
                }
            }
            let Some(principal) = opt_trimmed(req.principal.as_deref()) else {
                let decision = NetGrantDecision::fail_closed(&req.hosts, req.ambiguous);
                return Box::pin(async move { decision });
            };
            if self.store_target.is_none() {
                let decision = NetGrantDecision::fail_closed(&req.hosts, req.ambiguous);
                return Box::pin(async move { decision });
            }
            Box::pin(async move {
                match self.query_grants(&principal).await {
                    Ok(Some(grants)) => {
                        let mut consumed = lock_or_recover(&self.consumed_one_shot_grants);
                        evaluate_net_grants(
                            req,
                            &grants,
                            DEFAULT_SCOPE_ALIAS,
                            &mut consumed,
                            net_grant_covers_target,
                            net_deny_matches_target,
                        )
                    }
                    _ => NetGrantDecision::fail_closed(&req.hosts, req.ambiguous),
                }
            })
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        return;
    }
    let cfg = parse_config_cli_arg(std::env::args());
    #[cfg(unix)]
    let auth_factory: Option<NetAuthorizerFactory> = Some(std::sync::Arc::new(|host, env| {
        std::sync::Arc::new(unix_rpc::UnixRpcNetAuthorizer::from_host_and_env(
            host.store_target.as_deref(),
            env,
        ))
    }));
    #[cfg(not(unix))]
    let auth_factory: Option<NetAuthorizerFactory> = None;
    if let Err(e) = run_stdio_plugin_with_authorizer(cfg.as_deref(), auth_factory).await {
        eprintln!("[shell] {e}");
        std::process::exit(1);
    }
}
