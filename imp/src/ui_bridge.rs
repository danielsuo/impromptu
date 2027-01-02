//! Binary-only adapter wiring [`impromptu_ui::Ui`] into `imp` without coupling the `impromptu` lib.

use axum::body::Bytes;
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderName, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use clap::Parser as _;
use impromptu::widgets::{
    PairCreateOutput, PairCreateRequest, PairRevokeOutput, PairScope, PairState, PairStatusOutput,
    PairedDeviceSummary,
};
use impromptu_core::tool::TrustedConfig;
use impromptu_ui::static_host::{
    sanitize_static_user_name, ui_assets_root_from_env, validate_static_feedback_channel,
    StaticUiConfig, StaticUiHost, StaticUiHostBuilder, StoreEndpoint,
};
use std::any::Any;
use std::io::Write as _;
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn to_ui_scope(scope: PairScope) -> impromptu_ui::device_auth::DeviceScope {
    match scope {
        PairScope::Owner => impromptu_ui::device_auth::DeviceScope::Owner,
        PairScope::ReadOnly => impromptu_ui::device_auth::DeviceScope::ReadOnly,
    }
}

fn from_ui_scope(scope: impromptu_ui::device_auth::DeviceScope) -> PairScope {
    match scope {
        impromptu_ui::device_auth::DeviceScope::Owner => PairScope::Owner,
        impromptu_ui::device_auth::DeviceScope::ReadOnly => PairScope::ReadOnly,
    }
}

fn map_device_summary(d: impromptu_ui::device_auth::DeviceSummary) -> PairedDeviceSummary {
    PairedDeviceSummary {
        device_id: d.device_id,
        label: d.label,
        platform: d.platform,
        app_version: d.app_version,
        tailscale_login: d.tailscale_login,
        principal: d.principal,
        scopes: d.scopes.into_iter().map(from_ui_scope).collect(),
        created_at_ms: d.created_at_ms,
        last_seen_ms: d.last_seen_ms,
        refresh_expires_at_ms: d.refresh_expires_at_ms,
        revoked_at_ms: d.revoked_at_ms,
        revoke_reason: d.revoke_reason,
        current: d.current,
    }
}

pub struct EmbeddedUi(pub impromptu_ui::Ui);

fn register_ui_context_with_host(
    preset: &impromptu_ui::Ui,
    store_path: &Path,
    cfg_path: Option<&Path>,
    store_socket: Option<&Path>,
    ctx: &mut impromptu_core::Context,
) {
    impromptu_ui::register_attached_backend_resolver(impromptu::ctx_attached_backend);
    if let Some(host) = impromptu::default_plugin_store_host() {
        preset
            .clone()
            .with_store_host(host)
            .register_agent_ui_context(store_path, cfg_path, store_socket, ctx);
    } else {
        preset.register_agent_ui_context(store_path, cfg_path, store_socket, ctx);
    }
}

#[async_trait::async_trait]
impl impromptu::UiBackend for EmbeddedUi {
    fn as_any(&self) -> &dyn Any {
        &self.0
    }

    fn rpc_contract_methods(&self) -> Vec<impromptu_core::rpc::MethodSpec> {
        vec![impromptu_ui::rpc::widget_action_method_spec()]
    }

    fn has_env_auth_token(&self) -> bool {
        impromptu_ui::resolve_ui_auth_token(None, Some(Path::new("/dev/null")))
            .ok()
            .flatten()
            .is_some()
    }

    fn pair_create(&self, req: PairCreateRequest) -> Result<PairCreateOutput, String> {
        let store_refs: Vec<&Path> = req.store_paths.iter().map(PathBuf::as_path).collect();
        let (offline, ui_cfg) = impromptu_ui::tailscale::open_offline_device_store_for_config(
            req.config_path.as_deref(),
            &store_refs,
        )?;
        let local_base_url = impromptu_ui::tailscale::resolve_local_pairing_base_url(&ui_cfg);
        let base_url = req
            .base_url_override
            .or_else(|| impromptu_ui::tailscale::resolve_pairing_base_url(&ui_cfg))
            .unwrap_or_else(|| local_base_url.clone());
        let out = offline
            .start_pairing(impromptu_ui::tailscale::OfflinePairRequest {
                principal: req.principal,
                scope: to_ui_scope(req.scope),
                label: req.label,
                ttl_secs: req.ttl_secs,
                base_url: Some(base_url.clone()),
            })
            .map_err(|e| e.to_string())?;
        Ok(PairCreateOutput {
            pairing_id: out.pairing_id,
            code: out.code,
            qr_code: out.qr_code,
            qr_uri: out.qr_uri,
            web_pair_url: out.web_pair_url,
            base_url,
            local_base_url,
            instance_id: out.instance_id,
            principal: out.principal,
            scopes: out.scopes.into_iter().map(from_ui_scope).collect(),
            label: out.label,
            expires_in: out.expires_in,
            expires_at_ms: out.expires_at_ms,
            auth_dir: offline.auth_dir,
            device_auth_enabled: ui_cfg
                .device_auth
                .unwrap_or(!ui_cfg.allow_unauthenticated.unwrap_or(false)),
            public_url: ui_cfg.public_url,
        })
    }

    fn pair_list(
        &self,
        config_path: Option<&Path>,
        store_paths: &[PathBuf],
    ) -> Result<Vec<PairedDeviceSummary>, String> {
        let store_refs: Vec<&Path> = store_paths.iter().map(PathBuf::as_path).collect();
        let (offline, _) = impromptu_ui::tailscale::open_offline_device_store_for_config(
            config_path,
            &store_refs,
        )?;
        let list = offline.list_devices().map_err(|e| e.to_string())?;
        Ok(list.into_iter().map(map_device_summary).collect())
    }

    fn pair_revoke(
        &self,
        config_path: Option<&Path>,
        store_paths: &[PathBuf],
        device_id: Option<&str>,
        all: bool,
    ) -> Result<PairRevokeOutput, String> {
        let store_refs: Vec<&Path> = store_paths.iter().map(PathBuf::as_path).collect();
        let (offline, _) = impromptu_ui::tailscale::open_offline_device_store_for_config(
            config_path,
            &store_refs,
        )?;
        if all {
            let count = offline.revoke_all_devices().map_err(|e| e.to_string())?;
            return Ok(PairRevokeOutput {
                device_id: None,
                all: true,
                already_revoked: count == 0,
                revoked_count: count,
            });
        }
        let id = device_id.ok_or_else(|| "specify <DEVICE_ID> or --all".to_string())?;
        let outcome = offline.revoke_device(id).map_err(|e| e.to_string())?;
        Ok(PairRevokeOutput {
            device_id: Some(id.trim().to_string()),
            all: false,
            already_revoked: outcome.already_revoked,
            revoked_count: usize::from(!outcome.already_revoked),
        })
    }

    fn pair_status(
        &self,
        config_path: Option<&Path>,
        store_paths: &[PathBuf],
        pairing_id: &str,
    ) -> Result<PairStatusOutput, String> {
        use impromptu_ui::device_auth::PairingState;
        let store_refs: Vec<&Path> = store_paths.iter().map(PathBuf::as_path).collect();
        let (offline, _) = impromptu_ui::tailscale::open_offline_device_store_for_config(
            config_path,
            &store_refs,
        )?;
        let st = offline.pairing_status(pairing_id).map_err(|e| e.to_string())?;
        let state = match st.state {
            PairingState::Pending => PairState::Pending,
            PairingState::Consumed => PairState::Consumed,
            PairingState::Expired => PairState::Expired,
            PairingState::Burned => PairState::Burned,
            PairingState::NotFound => PairState::NotFound,
        };
        Ok(PairStatusOutput {
            pairing_id: st.pairing_id,
            state,
            expires_at_ms: st.expires_at_ms,
            consumed_at_ms: st.consumed_at_ms,
        })
    }

    fn render_qr_terminal(&self, payload: &str) -> Result<String, String> {
        let matrix = impromptu_ui::tailscale::encode_qr(payload)?;
        Ok(impromptu_ui::tailscale::render_qr_terminal(&matrix))
    }

    fn render_qr_ascii(&self, payload: &str) -> Result<String, String> {
        let matrix = impromptu_ui::tailscale::encode_qr(payload)?;
        Ok(impromptu_ui::tailscale::render_qr_ascii(&matrix))
    }

    async fn run_subcommand(
        &self,
        store: Option<&Path>,
        cfg: Option<&Path>,
        has_br: bool,
        args: impromptu::UiCliArgs,
    ) -> Result<(), String> {
        if has_br {
            return Err("--resume/--fork cannot be combined with ui".to_string());
        }
        #[cfg(all(
            feature = "pkg-store",
            feature = "pkg-store-http",
            feature = "pkg-postgres-store",
            feature = "pkg-services",
            feature = "pkg-swarm",
        ))]
        {
            run_colocated_ui_subcommand(&self.0, store, cfg, &args).await
        }
        #[cfg(not(all(
            feature = "pkg-store",
            feature = "pkg-store-http",
            feature = "pkg-postgres-store",
            feature = "pkg-services",
            feature = "pkg-swarm",
        )))]
        {
            run_storeless_ui_subcommand(&self.0, store, cfg, &args).await
        }
    }

    async fn run_static_subcommand(
        &self,
        plan: impromptu::StaticUiServePlan,
    ) -> Result<(), String> {
        run_static_ui_plan(plan, self.0.config.config_path.as_deref()).await
    }

    async fn wire(
        &self,
        opts: impromptu::UiWireOpts<'_>,
        resolved_store: Option<&Path>,
        idle: bool,
        ctx: &mut impromptu_core::Context,
    ) -> Result<(bool, Option<Box<dyn impromptu::UiHandle>>), String> {
        #[cfg(all(
            feature = "pkg-store",
            feature = "pkg-store-http",
            feature = "pkg-postgres-store",
            feature = "pkg-services",
            feature = "pkg-swarm",
        ))]
        {
            wire_colocated_ui(&self.0, opts, resolved_store, idle, ctx).await
        }
        #[cfg(not(all(
            feature = "pkg-store",
            feature = "pkg-store-http",
            feature = "pkg-postgres-store",
            feature = "pkg-services",
            feature = "pkg-swarm",
        )))]
        {
            wire_storeless_ui(&self.0, opts, resolved_store, idle, ctx).await
        }
    }
}

fn resolve_embedded_plugin_pack(
    plugin: &'static str,
    assets: impromptu::builtins::EmbeddedUiAssetList,
) -> impromptu_ui::EmbeddedPluginAssetPack {
    impromptu_ui::EmbeddedPluginAssetPack {
        plugin,
        assets: impromptu_ui_assets::lookup_plugin_pack(plugin).unwrap_or(assets),
    }
}

pub fn oss_embedded_ui() -> EmbeddedUi {
    let embedded_packs = impromptu::builtins::oss_embedded_plugin_ui_assets()
        .iter()
        .map(|&(plugin, assets)| resolve_embedded_plugin_pack(plugin, assets));
    let builtin_roots = impromptu::default_config::default_oss_plugin_roots();
    EmbeddedUi(
        impromptu_ui::Ui::auto_disabled()
            .with_builtin_plugin_roots(builtin_roots)
            .with_embedded_plugin_assets(embedded_packs),
    )
}

pub async fn try_run_static_ui_from_env() -> Option<Result<(), String>> {
    let cli = impromptu::AgentCli::try_parse().ok()?;
    let serve_args = cli.command.as_ref()?.as_ui_args()?;
    if serve_args.service || !serve_args.is_static_mode() {
        return None;
    }
    let owned_args = match serve_args.to_ui_cli_args() {
        Ok(a) => a,
        Err(e) => return Some(Err(e)),
    };
    let args = &owned_args;
    if !args.is_static_mode() {
        return None;
    }
    if cli.opts.store.is_some() || !cli.opts.stores.is_empty() {
        return Some(Err(
            "root --state / --states cannot be combined with static imp ui; use --endpoint <ID=URL>"
                .into(),
        ));
    }
    let has_br = cli.resume.is_some() || cli.opts.fork.is_some();
    let plan = match impromptu::resolve_static_ui_plan(args, cli.opts.output_format, has_br) {
        Ok(p) => p,
        Err(e) => return Some(Err(e)),
    };
    Some(run_static_ui_plan(plan, cli.opts.config.as_deref()).await)
}

fn build_static_shell_html(hash: &str, has_shell_boot: bool, base_path: &str) -> String {
    let boot_js = if has_shell_boot { "ui/shell_boot.js" } else { "ui/boot.js" };
    format!(
        "<!doctype html>\n\
<html lang=\"en\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <title>Impromptu</title>\n\
  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/ui/theme.css\">\n\
  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/ui/boot.css\">\n\
  <link rel=\"manifest\" href=\"{base_path}/manifest.webmanifest\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-static-ui=\"1\"></div>\n\
  <script type=\"module\" src=\"{base_path}/assets/{hash}/{boot_js}\"></script>\n\
</body>\n\
</html>\n"
    )
}

fn is_config_shared_roster(root: Option<&serde_json::Map<String, serde_json::Value>>) -> bool {
    let Some(root_obj) = root else {
        return false;
    };
    let Ok(entry) = impromptu_core::plugin::resolve_named_plugin_group(
        Some(root_obj),
        "store",
        "rbac",
        true,
        None,
        None,
    ) else {
        // Fail closed: if RBAC config cannot be parsed cleanly, never expose a static user_name.
        return true;
    };
    if !entry.config.is_null() && !entry.config.is_object() {
        return true;
    }
    if entry.config.get("tenancy").is_some_and(|v| !v.is_null()) {
        return true;
    }
    match entry.config.get("roster") {
        None | Some(serde_json::Value::Null) => false,
        Some(raw) => match serde_json::from_value::<impromptu_core::state::StoreRoster>(raw.clone())
        {
            Ok(roster) if roster.validate().is_ok() => roster.is_shared(),
            _ => true,
        },
    }
}

fn extract_static_ui_metadata(
    root: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Result<(Option<String>, Option<String>), String> {
    let ui_obj = root.and_then(|r| r.get("ui")).and_then(serde_json::Value::as_object);
    let feedback_channel = match ui_obj
        .and_then(|u| u.get("feedback"))
        .and_then(serde_json::Value::as_object)
        .and_then(|fb| fb.get("channel"))
        .filter(|v| !v.is_null())
    {
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| "ui.feedback.channel must be a string".to_string())?;
            Some(validate_static_feedback_channel(raw)?)
        }
        None => None,
    };
    let user_name = if is_config_shared_roster(root) {
        None
    } else {
        ui_obj
            .and_then(|u| u.get("user_name"))
            .and_then(serde_json::Value::as_str)
            .and_then(sanitize_static_user_name)
    };
    Ok((feedback_channel, user_name))
}

fn load_static_ui_config_root(
    cp: &Path,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let val = impromptu_core::config::load_config_json(cp)
        .map_err(|e| impromptu_core::redact::redact_secrets(&e))?;
    val.as_object()
        .cloned()
        .ok_or_else(|| format!("UI config {} must contain a top-level table", cp.display()))
}

fn build_static_host(
    plan: &impromptu::StaticUiServePlan,
    explicit_config: Option<&Path>,
    base_path: &str,
    ui_assets_root: Option<PathBuf>,
    plugin_subdirs: &[PathBuf],
    live_reload: bool,
) -> Result<StaticUiHost, String> {
    build_static_host_builder(plan, explicit_config, base_path, ui_assets_root, plugin_subdirs)?
        .live_reload(live_reload)
        .build()
        .map_err(|e| e.to_string())
}

fn build_static_host_builder(
    plan: &impromptu::StaticUiServePlan,
    explicit_config: Option<&Path>,
    base_path: &str,
    ui_assets_root: Option<PathBuf>,
    plugin_subdirs: &[PathBuf],
) -> Result<StaticUiHostBuilder, String> {
    let manifest: serde_json::Value = serde_json::from_str(impromptu_ui_assets::MANIFEST_JSON)
        .map_err(|e| format!("invalid embedded asset manifest: {e}"))?;
    let hash = manifest["asset_manifest_hash"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("none")
        .to_string();
    let ui_version = manifest["ui_version"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"))
        .to_string();

    let mut trusted_proxies = Vec::with_capacity(plan.trusted_proxies.len());
    for raw in &plan.trusted_proxies {
        let cidr = raw
            .parse::<impromptu_ui::settings::IpCidr>()
            .map_err(|e| format!("invalid trusted proxy CIDR '{raw}': {e}"))?;
        trusted_proxies.push(cidr);
    }

    let loaded_root = impromptu::runtime::resolve_config_path(explicit_config)
        .map(|cp| load_static_ui_config_root(&cp))
        .transpose()?;
    let (feedback_channel, user_name) = extract_static_ui_metadata(loaded_root.as_ref())?;
    let feedback_routing = impromptu_ui::settings::extract_ui_feedback_routing(
        loaded_root.as_ref().and_then(|r| r.get("ui")),
    )?;
    let mut cfg = StaticUiConfig {
        base_path: base_path.to_string(),
        ui_dir: if ui_assets_root.is_some() { None } else { plan.ui_dir.clone() },
        ui_assets_root,
        ui_assets_plugin_subdirs: if plugin_subdirs.is_empty() {
            vec![PathBuf::from("packages")]
        } else {
            plugin_subdirs.to_vec()
        },
        default_store: plan.default_store.clone(),
        allowed_store_origins: plan.cors_origins.clone(),
        allow_any_https_store: plan.allow_any_https_store,
        ui_version,
        asset_manifest_hash: hash.clone(),
        trusted_proxies,
        feedback_channel,
        feedback_default_destination: feedback_routing.default_destination,
        feedback_github_repo: Some(feedback_routing.github_repo),
        user_name,
        ..StaticUiConfig::default()
    };
    if let Some(limit) = plan.max_proxy_body_bytes {
        cfg.max_proxy_body_bytes = limit;
    }
    if let Some(timeout) = plan.proxy_connect_timeout {
        cfg.proxy_connect_timeout = timeout;
    }
    for st in &plan.stores {
        if st.same_origin_proxy {
            let parsed = reqwest::Url::parse(&st.url)
                .map_err(|e| format!("invalid proxy store '{}' URL: {e}", st.id))?;
            cfg.proxy_stores.insert(st.id.clone(), parsed);
        } else {
            cfg.default_stores.push(StoreEndpoint {
                id: st.id.clone(),
                url: st.url.clone(),
                label: st.label.clone(),
                proxied: false,
            });
        }
    }

    let (plugin_packs, mut disabled_plugins) =
        impromptu::builtins::resolve_oss_static_plugin_packs(explicit_config)?;
    // `feedback` has no embedded UI asset pack of its own, but Workbench gates its topbar
    // feedback button on `disabled[]` containing `"feedback"` when no channel is configured.
    if let Some(root) = loaded_root.as_ref() {
        if !impromptu_core::plugin::is_plugin_name_enabled_in_config(
            Some(root),
            "agent",
            "feedback",
            true,
            None,
            None,
        ) && !disabled_plugins.iter().any(|n| n == "feedback")
        {
            disabled_plugins.push("feedback".to_string());
        }
    }
    let enabled_plugins: Vec<&str> = plugin_packs.iter().map(|(plugin, _)| *plugin).collect();
    let has_shell_boot = (impromptu_ui_assets::lookup_asset)("ui/shell_boot.js").is_some();
    let shell_html = Bytes::from(build_static_shell_html(&hash, has_shell_boot, base_path));
    let mut builder = StaticUiHost::builder(cfg)
        .embedded_asset("index.html", shell_html.clone())
        .embedded_asset("shell.html", shell_html)
        .embedded_asset("sw.js", Bytes::from_static(impromptu_ui_assets::SW_JS))
        .embedded_asset(
            "manifest.webmanifest",
            Bytes::from_static(
                br#"{"name":"Impromptu","short_name":"Impromptu","start_url":"/","display":"standalone","scope":"/"}"#,
            ),
        )
        .embedded_plugin_packs(
            plugin_packs
                .into_iter()
                .map(|(plugin, assets)| resolve_embedded_plugin_pack(plugin, assets)),
        )
        .enabled_plugins(enabled_plugins)
        .disabled_plugins(disabled_plugins);
    for idx in 0..impromptu_ui_assets::asset_count() {
        if let Some((path, bytes)) = impromptu_ui_assets::asset_at(idx) {
            if hash != "none" {
                builder = builder
                    .embedded_asset(format!("assets/{hash}/{path}"), Bytes::from_static(bytes));
            }
            builder = builder.embedded_asset(format!("assets/{path}"), Bytes::from_static(bytes));
        }
    }
    Ok(builder)
}

async fn run_static_ui_plan(
    mut plan: impromptu::StaticUiServePlan,
    explicit_config: Option<&Path>,
) -> Result<(), String> {
    let addrs = impromptu::resolve_static_bind_addrs(&plan.listen, plan.allow_remote).await?;
    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let supervised_policy =
        colocated::resolve_supervised_proxy_policy(&plan, &addrs, explicit_config)?;
    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    if let Some(ref policy) = supervised_policy {
        for cidr in policy.trusted_proxy_cidrs() {
            if !plan.trusted_proxies.contains(&cidr) {
                plan.trusted_proxies.push(cidr);
            }
        }
    }
    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let _ = &mut plan;
    #[cfg(all(
        unix,
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let ts_bridge =
        impromptu::store_server::resolve_supervised_tailscale_ui_bridge(&plan, explicit_config)?;

    let ui_assets_root = if plan.ui_dir.is_some() { None } else { ui_assets_root_from_env() };
    let mut host_builder =
        build_static_host_builder(&plan, explicit_config, "", ui_assets_root, &[])?;
    #[cfg(all(
        unix,
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    if let Some(ref ts) = ts_bridge {
        host_builder = host_builder.tailscale_unix_upstream(
            ts.store_id.clone(),
            ts.store_socket.clone(),
            ts.bridge_token(),
        );
    }
    #[cfg(not(all(
        unix,
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let _ = &mut host_builder;
    let host = host_builder.build().map_err(|e| e.to_string())?;
    let proxy_enabled = host.proxy_enabled();
    let stores_json =
        serde_json::to_value(host.stores()).unwrap_or(serde_json::Value::Array(Vec::new()));
    let store_count = host.stores().len();
    let app = host.router();

    let listener = TcpListener::bind(addrs.as_slice())
        .await
        .map_err(|e| format!("failed to bind static imp ui '{}': {e}", plan.listen))?;
    let local_addr = listener.local_addr().map_err(|e| format!("local_addr failed: {e}"))?;
    #[cfg(all(
        unix,
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let ts_listener = ts_bridge
        .as_ref()
        .map(|ts| {
            impromptu::store_server::TailscaleServeUnixListener::bind(
                &ts.serve_socket,
                ts.expected_daemon_uid,
            )
            .map_err(|e| {
                format!(
                    "failed to bind Tailscale serve_socket '{}': {e}",
                    ts.serve_socket.display()
                )
            })
        })
        .transpose()?;
    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let app = match supervised_policy {
        Some(policy) => {
            colocated::layer_proxy_policy(app, policy, local_addr, "", explicit_config, None)
        }
        None => app,
    };
    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let app = colocated::layer_oss_version_metadata(app, "", explicit_config);
    let url = format!("http://{local_addr}");
    let shutdown = CancellationToken::new();
    let sig_task = impromptu::runtime::spawn_signal_shutdown(&shutdown);
    match plan.output_format {
        impromptu::OutputFormat::Json | impromptu::OutputFormat::Jsonl => {
            println!(
                "{}",
                serde_json::json!({
                    "event": "listening",
                    "role": "ui",
                    "static_only": true,
                    "addr": local_addr.to_string(),
                    "url": url,
                    "proxy_enabled": proxy_enabled,
                    "default_store": plan.default_store,
                    "stores": stores_json,
                })
            );
        }
        impromptu::OutputFormat::Text => {
            println!(
                "imp ui listening on {url} (static_only=true, stores={store_count}, proxy={proxy_enabled})"
            );
        }
    }
    let _ = std::io::stdout().flush();

    #[cfg(all(
        unix,
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let serve_res = match ts_listener {
        Some(unix_listener) => {
            colocated::serve_ui_tcp_and_tailscale_unix(listener, unix_listener, app, shutdown).await
        }
        None => serve_ui_with_drain(listener, app, shutdown)
            .await
            .map_err(|e| format!("static imp ui server error: {e}")),
    };
    #[cfg(not(all(
        unix,
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let serve_res = serve_ui_with_drain(listener, app, shutdown)
        .await
        .map_err(|e| format!("static imp ui server error: {e}"));
    sig_task.abort();
    let _ = sig_task.await;
    serve_res
}

const UI_SHUTDOWN_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

async fn serve_ui_with_drain(
    listener: TcpListener,
    app: axum::Router,
    shutdown: CancellationToken,
) -> std::io::Result<()> {
    use std::future::IntoFuture as _;
    let serve_fut = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned())
    .into_future();
    tokio::pin!(serve_fut);
    tokio::select! {
        res = &mut serve_fut => res,
        () = shutdown.cancelled() => {
            tokio::time::timeout(UI_SHUTDOWN_DRAIN_TIMEOUT, &mut serve_fut)
                .await
                .unwrap_or(Ok(()))
        }
    }
}

fn format_listen_addr(bind: &str, port: u16) -> String {
    let b = bind.trim();
    if b.contains(':') && !b.starts_with('[') {
        format!("[{b}]:{port}")
    } else {
        format!("{b}:{port}")
    }
}

fn resolve_effective_cfg(preset: &impromptu_ui::Ui, cfg: Option<&Path>) -> Option<PathBuf> {
    cfg.map(Path::to_path_buf)
        .or_else(|| preset.config.config_path.clone().filter(|p| p.is_file()))
        .or_else(|| impromptu_core::config::resolve_config_path(None))
}

#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
)))]
use storeless::{run_storeless_ui_subcommand, wire_storeless_ui};

#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
)))]
mod storeless {
    use super::*;

    const MISSING_PROVIDER_ERR: &str =
        "colocated store_http provider is not compiled into this binary (missing pkg-store-http); pass `ui --endpoint <ID=URL>` for a remote store or rebuild with default features";

    struct StorelessUiHandle {
        shutdown: CancellationToken,
        task: tokio::task::JoinHandle<Result<(), String>>,
    }

    #[async_trait::async_trait]
    impl impromptu::UiHandle for StorelessUiHandle {
        async fn shutdown(self: Box<Self>) {
            self.shutdown.cancel();
            let _ = self.task.await;
        }
    }

    async fn spawn_empty_static_ui(
        plan: &impromptu::StaticUiServePlan,
        cfg_ref: Option<&Path>,
        base_path: &str,
        shutdown: CancellationToken,
    ) -> Result<(std::net::SocketAddr, StorelessUiHandle), String> {
        let addrs = impromptu::resolve_static_bind_addrs(&plan.listen, plan.allow_remote).await?;
        let host = build_static_host(plan, cfg_ref, base_path, ui_assets_root_from_env(), &[], false)?;
        let listener = TcpListener::bind(addrs.as_slice())
            .await
            .map_err(|e| format!("failed to bind static imp ui '{}': {e}", plan.listen))?;
        let addr = listener.local_addr().map_err(|e| format!("local_addr failed: {e}"))?;
        let app = host.router();
        let stop = shutdown.clone();
        let task = tokio::spawn(async move {
            serve_ui_with_drain(listener, app, stop)
                .await
                .map_err(|e| format!("static imp ui server error: {e}"))
        });
        Ok((addr, StorelessUiHandle { shutdown, task }))
    }

    pub(super) async fn run_storeless_ui_subcommand(
        preset: &impromptu_ui::Ui,
        store: Option<&Path>,
        cfg: Option<&Path>,
        args: &impromptu::UiCliArgs,
    ) -> Result<(), String> {
        if store.is_some() || args.legacy_store_path().is_some() {
            return Err(MISSING_PROVIDER_ERR.into());
        }
        let config_path = resolve_effective_cfg(preset, cfg);
        let cfg_ref = config_path.as_deref();
        let ui_cfg = impromptu_ui::settings::load_ui_config(cfg_ref)?;
        let bind = if args.bind == "127.0.0.1" {
            ui_cfg.bind.clone().unwrap_or_else(|| args.bind.clone())
        } else {
            args.bind.clone()
        };
        let port = if args.port == 7700 { ui_cfg.port.unwrap_or(args.port) } else { args.port };
        let plan = impromptu::StaticUiServePlan {
            listen: format_listen_addr(&bind, port),
            allow_remote: args.allow_remote || ui_cfg.allow_remote.unwrap_or(false),
            ui_dir: if ui_assets_root_from_env().is_some() {
                None
            } else {
                ui_cfg.frontend_dir.as_deref().and_then(impromptu_core::config::resolve_path)
            },
            default_store: None,
            stores: Vec::new(),
            cors_origins: ui_cfg.cors_origins,
            allow_any_https_store: false,
            max_proxy_body_bytes: None,
            proxy_connect_timeout: None,
            trusted_proxies: ui_cfg.trusted_proxies.iter().map(ToString::to_string).collect(),
            output_format: impromptu::OutputFormat::Text,
        };
        run_static_ui_plan(plan, cfg_ref).await
    }

    pub(super) async fn wire_storeless_ui(
        preset: &impromptu_ui::Ui,
        opts: impromptu::UiWireOpts<'_>,
        resolved_store: Option<&Path>,
        idle: bool,
        ctx: &mut impromptu_core::Context,
    ) -> Result<(bool, Option<Box<dyn impromptu::UiHandle>>), String> {
        let trusted = TrustedConfig::get_from(ctx);
        let cfg_p = impromptu_core::pkg::runtime::config_path(&trusted);
        let attached_store = resolved_store.or(opts.store);
        if let Some(sp) = attached_store {
            super::register_ui_context_with_host(preset, sp, cfg_p.as_deref(), opts.store_socket, ctx);
        }
        let is_child = impromptu::runtime::is_child_agent_process(&trusted);
        if is_child && opts.ui_port.is_none() {
            return Ok((false, None));
        }
        let config_path = resolve_effective_cfg(preset, cfg_p.as_deref());
        let ui_cfg = impromptu_ui::settings::load_ui_config(config_path.as_deref())?;
        if !(preset.is_auto_start() || opts.ui || ui_cfg.enabled || opts.ui_port.is_some()) {
            return Ok((false, None));
        }
        if attached_store.is_some() {
            return Err(MISSING_PROVIDER_ERR.into());
        }
        let base_path = impromptu_ui::settings::normalize_base_path(&ui_cfg.base_path)?;
        let bind = ui_cfg.bind.unwrap_or_else(|| "127.0.0.1".to_string());
        let port = opts.ui_port.or(ui_cfg.port).unwrap_or(7700);
        let plan = impromptu::StaticUiServePlan {
            listen: format_listen_addr(&bind, port),
            allow_remote: ui_cfg.allow_remote.unwrap_or(false),
            ui_dir: if ui_assets_root_from_env().is_some() {
                None
            } else {
                ui_cfg.frontend_dir.as_deref().and_then(impromptu_core::config::resolve_path)
            },
            default_store: None,
            stores: Vec::new(),
            cors_origins: ui_cfg.cors_origins,
            allow_any_https_store: false,
            max_proxy_body_bytes: None,
            proxy_connect_timeout: None,
            trusted_proxies: ui_cfg.trusted_proxies.iter().map(ToString::to_string).collect(),
            output_format: impromptu::OutputFormat::Text,
        };
        if idle {
            let addr_slot = std::sync::Arc::clone(&preset.addr);
            let allow = opts.ui_port.is_some() || !is_child;
            ctx.source_with_ctx(move |_ac, _sink, stop| {
                let plan = plan.clone();
                let config_path = config_path.clone();
                let base_path = base_path.clone();
                let addr_slot = std::sync::Arc::clone(&addr_slot);
                async move {
                    if !allow {
                        return;
                    }
                    match spawn_empty_static_ui(
                        &plan,
                        config_path.as_deref(),
                        &base_path,
                        stop.child_token(),
                    )
                    .await
                    {
                        Ok((addr, handle)) => {
                            *impromptu_core::lock_or_recover(&addr_slot) = Some(addr);
                            stop.cancelled().await;
                            handle.shutdown.cancel();
                            let _ = handle.task.await;
                        }
                        Err(e) => eprintln!("[ui] failed to start server: {e}"),
                    }
                }
            });
            return Ok((true, None));
        }
        let (addr, handle) = spawn_empty_static_ui(
            &plan,
            config_path.as_deref(),
            &base_path,
            ctx.cancel.child_token(),
        )
        .await?;
        *impromptu_core::lock_or_recover(&preset.addr) = Some(addr);
        Ok((false, Some(Box::new(handle) as Box<dyn impromptu::UiHandle>)))
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use colocated::{run_colocated_ui_subcommand, wire_colocated_ui};

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
mod colocated {
    use super::*;

    #[derive(Clone)]
    struct ColocatedUiLaunch {
        store: Option<PathBuf>,
        store_from_cli: bool,
        preset_store: Option<PathBuf>,
        store_socket: Option<PathBuf>,
        config_path: Option<PathBuf>,
        bind: String,
        port: u16,
        allow_remote: bool,
        allow_unauthenticated: bool,
        auth_token: Option<String>,
        device_auth: bool,
        auth_dir: Option<PathBuf>,
        base_path: String,
        public_url: Option<String>,
        cors_origins: Vec<String>,
        trusted_proxies: Vec<String>,
        ui_dir: Option<PathBuf>,
        ui_assets_root: Option<PathBuf>,
        plugin_subdirs: Vec<PathBuf>,
        live_reload: bool,
    }

    const MAX_AUTH_REWRITE_BODY_BYTES: usize = 64 * 1024;

    #[derive(Clone)]
    struct ColocatedProxyState {
        policy: impromptu::ColocatedProxyPolicy,
        endpoint: impromptu::store_server::ProxiedUiEndpointCtx,
        commit_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
    }

    struct ColocatedUiHandle {
        addr: SocketAddr,
        primary_store_path: Option<PathBuf>,
        shutdown: CancellationToken,
        task: tokio::task::JoinHandle<Result<(), String>>,
        setup_worker: Option<tokio::task::JoinHandle<()>>,
        colocated: impromptu::ColocatedStoreHttp,
    }

    impl ColocatedUiHandle {
        async fn stop(self) -> Result<(), String> {
            self.shutdown.cancel();
            self.colocated.cancel();
            let stop_worker = async move {
                if let Some(mut worker) = self.setup_worker {
                    if tokio::time::timeout(std::time::Duration::from_secs(2), &mut worker)
                        .await
                        .is_err()
                    {
                        worker.abort();
                    }
                }
            };
            let (joined, (), ()) =
                tokio::join!(self.task, stop_worker, self.colocated.shutdown());
            joined.unwrap_or_else(|e| Err(format!("colocated UI server task failed: {e}")))
        }
    }

    #[async_trait::async_trait]
    impl impromptu::UiHandle for ColocatedUiHandle {
        async fn shutdown(self: Box<Self>) {
            let _ = self.stop().await;
        }
    }

    fn collect_header<'a>(
        headers: &'a axum::http::HeaderMap,
        name: &str,
    ) -> Vec<Option<&'a str>> {
        headers.get_all(name).iter().map(|v| v.to_str().ok()).collect()
    }

    async fn colocated_proxy_middleware(
        State(state): State<ColocatedProxyState>,
        mut req: Request,
        next: Next,
    ) -> Response {
        let policy = &state.policy;
        let is_commit = req.method() == axum::http::Method::POST
            && req.uri().path().ends_with("/api/v1/commit");
        let ts_unix_peer = req
            .extensions()
            .get::<ConnectInfo<impromptu::store_server::TailscaleUnixPeerCred>>()
            .map(|c| c.0);
        let action = {
            let headers = req.headers();
            let peer_ip = if ts_unix_peer.is_some() {
                None
            } else {
                req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip())
            };
            let hosts = collect_header(headers, header::HOST.as_str());
            let origins = collect_header(headers, header::ORIGIN.as_str());
            let sec_fetch_sites = collect_header(headers, "sec-fetch-site");
            let cookies = collect_header(headers, header::COOKIE.as_str());
            let connections = collect_header(headers, header::CONNECTION.as_str());
            let x_forwarded_hosts = collect_header(headers, "x-forwarded-host");
            let x_forwarded_protos = collect_header(headers, "x-forwarded-proto");
            let store_uid_headers = collect_header(headers, impromptu::COLOCATED_STORE_UID_HEADER);
            let has_any_forwarded_header = !x_forwarded_hosts.is_empty()
                || !x_forwarded_protos.is_empty()
                || headers.contains_key("forwarded")
                || headers.contains_key("x-real-ip")
                || headers.contains_key("via")
                || headers.keys().any(|k| {
                    let n = k.as_str();
                    n.starts_with("x-forwarded-") || n.starts_with("tailscale-")
                });
            let view = impromptu::ColocatedProxyReq {
                method: req.method().as_str(),
                path: req.uri().path(),
                peer_ip,
                has_authorization: headers.contains_key(header::AUTHORIZATION),
                has_access_control_request_method: headers
                    .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD),
                has_tailscale_funnel: headers
                    .contains_key(impromptu::COLOCATED_TAILSCALE_FUNNEL_HEADER),
                hosts: &hosts,
                origins: &origins,
                sec_fetch_sites: &sec_fetch_sites,
                cookies: &cookies,
                connections: &connections,
                x_forwarded_hosts: &x_forwarded_hosts,
                x_forwarded_protos: &x_forwarded_protos,
                has_any_forwarded_header,
                store_uid_headers: &store_uid_headers,
            };
            let decision = if ts_unix_peer.is_some() {
                policy.evaluate_tailscale_unix(&view)
            } else {
                policy.evaluate(&view)
            };
            match decision {
                Ok(a) => a,
                Err(impromptu::ColocatedProxyReject::BadRequest(msg)) => {
                    return (StatusCode::BAD_REQUEST, msg).into_response();
                }
                Err(impromptu::ColocatedProxyReject::Forbidden(msg)) => {
                    return (StatusCode::FORBIDDEN, msg).into_response();
                }
            }
        };

        if let Some(cred) = ts_unix_peer {
            req.extensions_mut()
                .insert(impromptu_ui::static_host::VerifiedTailscaleUnixPeer { uid: cred.uid });
            if !req.headers().contains_key("x-forwarded-proto") {
                req.headers_mut().insert(
                    HeaderName::from_static("x-forwarded-proto"),
                    HeaderValue::from_static("https"),
                );
            }
        } else {
            req.extensions_mut()
                .remove::<impromptu_ui::static_host::VerifiedTailscaleUnixPeer>();
        }

        let mut stripped_proxy_hdr = false;
        for name in &action.strip_headers {
            if req.headers_mut().remove(name.as_str()).is_some()
                && !name.eq_ignore_ascii_case("x-imp-principal")
            {
                stripped_proxy_hdr = true;
            }
        }
        if stripped_proxy_hdr && !req.headers().contains_key(header::VIA) {
            req.headers_mut()
                .insert(header::VIA, HeaderValue::from_static("1.1 imp-static-host"));
        }
        if let Some(tok) = action.inject_bearer() {
            let Ok(mut val) = HeaderValue::from_str(&format!("Bearer {tok}")) else {
                return (StatusCode::INTERNAL_SERVER_ERROR, "invalid auth header").into_response();
            };
            val.set_sensitive(true);
            req.headers_mut().insert(header::AUTHORIZATION, val);
        }
        if let Some(ref orig) = action.rewrite_origin {
            let Ok(val) = HeaderValue::from_str(orig) else {
                return (StatusCode::INTERNAL_SERVER_ERROR, "invalid origin header")
                    .into_response();
            };
            req.headers_mut().insert(header::ORIGIN, val);
        }
        if let Some(ref uid) = action.inject_store_uid {
            let Ok(val) = HeaderValue::from_str(uid) else {
                return (StatusCode::INTERNAL_SERVER_ERROR, "invalid store_uid header")
                    .into_response();
            };
            req.headers_mut()
                .insert(HeaderName::from_static(impromptu::COLOCATED_STORE_UID_HEADER), val);
        }
        if action.auth_rewrite.is_some() {
            req.headers_mut().remove(header::ACCEPT_ENCODING);
        }

        let injected_bearer = action.inject_bearer().is_some();
        let mut resp = next.run(req).await;
        resp.headers_mut().remove(impromptu::COLOCATED_LOOPBACK_AUTO_AUTH_HEADER);
        if injected_bearer && policy.is_loopback_proxy_auth_gated() {
            resp.headers_mut().insert(
                HeaderName::from_static(impromptu::COLOCATED_LOOPBACK_AUTO_AUTH_HEADER),
                HeaderValue::from_static(impromptu::COLOCATED_LOOPBACK_AUTO_AUTH_PROXY_GATED),
            );
        }
        if let Some(ref rewrite) = action.auth_rewrite {
            if resp.status() == StatusCode::OK
                && !resp.headers().contains_key(header::CONTENT_ENCODING)
            {
                let (mut parts, body) = resp.into_parts();
                let Ok(bytes) = axum::body::to_bytes(body, MAX_AUTH_REWRITE_BODY_BYTES).await
                else {
                    return (StatusCode::BAD_GATEWAY, "upstream auth response too large")
                        .into_response();
                };
                let out_bytes = match impromptu::store_server::rewrite_proxied_auth_response(
                    rewrite,
                    &state.endpoint,
                    &bytes,
                )
                .await
                {
                    Some(rewritten) => axum::body::Bytes::from(rewritten),
                    None => bytes,
                };
                parts.headers.remove(header::CONTENT_LENGTH);
                if let Ok(len_hv) = HeaderValue::from_str(&out_bytes.len().to_string()) {
                    parts.headers.insert(header::CONTENT_LENGTH, len_hv);
                }
                resp = Response::from_parts(parts, axum::body::Body::from(out_bytes));
            }
        }
        if is_commit && resp.status().is_success() {
            if let Some(ref notify) = state.commit_notify {
                notify.notify_one();
            }
        }
        if action.force_secure_cookie && resp.headers().contains_key(header::SET_COOKIE) {
            let rewritten: Vec<HeaderValue> = resp
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|v| {
                    let raw = v.to_str().ok()?;
                    match impromptu::ensure_set_cookie_secure(raw) {
                        Some(updated) => HeaderValue::from_str(&updated).ok(),
                        None => Some(v.clone()),
                    }
                })
                .collect();
            resp.headers_mut().remove(header::SET_COOKIE);
            for val in rewritten {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
        }
        resp
    }

    #[cfg(unix)]
    const _: () = {
        let a = impromptu::store_server::TAILSCALE_BRIDGE_TOKEN_HEADER.as_bytes();
        let b = impromptu_ui::static_host::TAILSCALE_BRIDGE_TOKEN_HEADER.as_bytes();
        assert!(a.len() == b.len(), "TAILSCALE_BRIDGE_TOKEN_HEADER length mismatch");
        let mut i = 0;
        while i < a.len() {
            assert!(a[i] == b[i], "TAILSCALE_BRIDGE_TOKEN_HEADER mismatch");
            i += 1;
        }
    };

    #[cfg(unix)]
    async fn serve_ui_tailscale_unix_with_drain(
        listener: impromptu::store_server::TailscaleServeUnixListener,
        app: axum::Router,
        shutdown: CancellationToken,
    ) -> std::io::Result<()> {
        use std::future::IntoFuture as _;
        let serve_fut = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<impromptu::store_server::TailscaleUnixPeerCred>(),
        )
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .into_future();
        tokio::pin!(serve_fut);
        tokio::select! {
            res = &mut serve_fut => res,
            () = shutdown.cancelled() => {
                tokio::time::timeout(UI_SHUTDOWN_DRAIN_TIMEOUT, &mut serve_fut)
                    .await
                    .unwrap_or(Ok(()))
            }
        }
    }

    #[cfg(unix)]
    pub(super) async fn serve_ui_tcp_and_tailscale_unix(
        tcp_listener: TcpListener,
        unix_listener: impromptu::store_server::TailscaleServeUnixListener,
        app: axum::Router,
        shutdown: CancellationToken,
    ) -> Result<(), String> {
        let tcp_stop = shutdown.clone();
        let unix_stop = shutdown.clone();
        let tcp_app = app.clone();
        let tcp_fut = async move {
            let res = serve_ui_with_drain(tcp_listener, tcp_app, tcp_stop.clone()).await;
            if res.is_err() {
                tcp_stop.cancel();
            }
            res
        };
        let unix_fut = async move {
            let res =
                serve_ui_tailscale_unix_with_drain(unix_listener, app, unix_stop.clone()).await;
            if res.is_err() {
                unix_stop.cancel();
            }
            res
        };
        let (tcp_res, unix_res) = tokio::join!(tcp_fut, unix_fut);
        tcp_res.map_err(|e| format!("static imp ui server error: {e}"))?;
        unix_res.map_err(|e| format!("static imp ui Tailscale Unix server error: {e}"))
    }

    pub(super) fn resolve_supervised_proxy_policy(
        plan: &impromptu::StaticUiServePlan,
        addrs: &[SocketAddr],
        explicit_config: Option<&Path>,
    ) -> Result<Option<impromptu::ColocatedProxyPolicy>, String> {
        let has_env_ui_token = impromptu_ui::resolve_ui_auth_token(None, Some(Path::new("/dev/null")))
            .ok()
            .flatten()
            .is_some();
        impromptu::store_server::resolve_supervised_static_ui_policy(
            plan,
            addrs,
            explicit_config,
            has_env_ui_token,
        )
    }

    const MAX_VERSION_REWRITE_BODY_BYTES: usize = 256 * 1024;

    #[derive(Clone)]
    struct OssVersionMetaState {
        version_path: String,
        config_path: Option<PathBuf>,
    }

    async fn oss_version_metadata_middleware(
        State(state): State<OssVersionMetaState>,
        req: Request,
        next: Next,
    ) -> Response {
        let is_version_get =
            req.method() == axum::http::Method::GET && req.uri().path() == state.version_path;
        let resp = next.run(req).await;
        if !is_version_get
            || resp.status() != StatusCode::OK
            || resp.headers().contains_key(header::CONTENT_ENCODING)
        {
            return resp;
        }
        let (mut parts, body) = resp.into_parts();
        let Ok(bytes) = axum::body::to_bytes(body, MAX_VERSION_REWRITE_BODY_BYTES).await else {
            return (StatusCode::BAD_GATEWAY, "version response too large").into_response();
        };
        let raw = bytes.clone();
        let cfg_path = state.config_path.clone();
        let out_bytes = tokio::task::spawn_blocking(move || {
            impromptu::supervise::enrich_runtime_oss_version_json(&raw, cfg_path.as_deref())
        })
        .await
        .ok()
        .flatten()
        .map_or(bytes, Bytes::from);
        parts.headers.remove(header::CONTENT_LENGTH);
        if let Ok(len_hv) = HeaderValue::from_str(&out_bytes.len().to_string()) {
            parts.headers.insert(header::CONTENT_LENGTH, len_hv);
        }
        Response::from_parts(parts, axum::body::Body::from(out_bytes))
    }

    pub(super) fn layer_oss_version_metadata(
        app: axum::Router,
        base_path: &str,
        config_path: Option<&Path>,
    ) -> axum::Router {
        let trimmed = base_path.trim_end_matches('/');
        app.layer(middleware::from_fn_with_state(
            OssVersionMetaState {
                version_path: format!("{trimmed}/api/version"),
                config_path: config_path.map(Path::to_path_buf),
            },
            oss_version_metadata_middleware,
        ))
    }

    pub(super) fn layer_proxy_policy(
        app: axum::Router,
        policy: impromptu::ColocatedProxyPolicy,
        local_addr: SocketAddr,
        base_path: &str,
        config_path: Option<&Path>,
        commit_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
    ) -> axum::Router {
        let endpoint = impromptu::store_server::ProxiedUiEndpointCtx {
            local_addr,
            base_path: base_path.to_string(),
            config_path: config_path.map(Path::to_path_buf),
            loopback_trusted_proxy: policy.has_loopback_trusted_proxy(),
        };
        app.layer(middleware::from_fn_with_state(
            ColocatedProxyState { policy, endpoint, commit_notify },
            colocated_proxy_middleware,
        ))
    }

    async fn start_colocated_ui(
        launch: &ColocatedUiLaunch,
        shutdown: CancellationToken,
    ) -> Result<ColocatedUiHandle, String> {
        if launch.ui_assets_root.is_none() {
            if let Some(d) = launch.ui_dir.as_ref().filter(|d| !d.is_dir()) {
                return Err(format!("frontend directory not found: {}", d.display()));
            }
        }
        let listen = format_listen_addr(&launch.bind, launch.port);
        let addrs = impromptu::resolve_static_bind_addrs(&listen, launch.allow_remote).await?;
        let non_loopback = addrs.iter().any(|a| !a.ip().to_canonical().is_loopback());
        let default_auth_dir = impromptu_ui::settings::default_auth_dir();
        let colocated = impromptu::start_colocated_store_http(impromptu::ColocatedStoreHttpOpts {
            store: launch.store.as_deref(),
            store_from_cli: launch.store_from_cli,
            preset_store: launch.preset_store.as_deref(),
            store_socket: launch.store_socket.as_deref(),
            config_path: launch.config_path.as_deref(),
            bind_host: &launch.bind,
            non_loopback,
            allow_remote: launch.allow_remote,
            allow_unauthenticated: launch.allow_unauthenticated,
            auth_token: launch.auth_token.as_deref(),
            device_auth: launch.device_auth,
            auth_dir: launch.auth_dir.as_deref(),
            default_auth_dir: &default_auth_dir,
            ui_base_path: &launch.base_path,
            public_url: launch.public_url.as_deref(),
            cors_origins: &launch.cors_origins,
            trusted_proxies: &launch.trusted_proxies,
        })
        .await?;

        let plan = impromptu::StaticUiServePlan {
            listen: listen.clone(),
            allow_remote: launch.allow_remote,
            ui_dir: launch.ui_dir.clone(),
            default_store: Some(colocated.default_store().to_string()),
            stores: colocated.stores().to_vec(),
            cors_origins: launch.cors_origins.clone(),
            allow_any_https_store: false,
            max_proxy_body_bytes: None,
            proxy_connect_timeout: None,
            trusted_proxies: launch.trusted_proxies.clone(),
            output_format: impromptu::OutputFormat::Text,
        };
        let host = match build_static_host(
            &plan,
            launch.config_path.as_deref(),
            &launch.base_path,
            launch.ui_assets_root.clone(),
            &launch.plugin_subdirs,
            launch.live_reload,
        )
        {
            Ok(h) => h,
            Err(e) => {
                colocated.shutdown().await;
                return Err(e);
            }
        };
        let listener = match TcpListener::bind(addrs.as_slice()).await {
            Ok(l) => l,
            Err(e) => {
                colocated.shutdown().await;
                return Err(format!("failed to bind imp ui '{listen}': {e}"));
            }
        };
        let addr = match listener.local_addr() {
            Ok(a) => a,
            Err(e) => {
                colocated.shutdown().await;
                return Err(format!("local_addr failed: {e}"));
            }
        };
        let primary_store_path = colocated.primary_store_path().map(Path::to_path_buf);
        let (commit_notify, setup_worker) = match colocated.primary_local_store() {
            Some(store) => {
                let notify = std::sync::Arc::new(tokio::sync::Notify::new());
                let worker = impromptu::spawn_colocated_setup_worker(
                    colocated.default_store().to_string(),
                    store.clone(),
                    launch.config_path.clone(),
                    std::sync::Arc::clone(&notify),
                    shutdown.child_token(),
                );
                (Some(notify), Some(worker))
            }
            None => (None, None),
        };
        let app = layer_proxy_policy(
            host.router(),
            colocated.policy(),
            addr,
            &launch.base_path,
            launch.config_path.as_deref(),
            commit_notify,
        );
        let app = layer_oss_version_metadata(app, &launch.base_path, launch.config_path.as_deref());
        let stop = shutdown.clone();
        let task = tokio::spawn(async move {
            serve_ui_with_drain(listener, app, stop)
                .await
                .map_err(|e| format!("imp ui server error: {e}"))
        });
        Ok(ColocatedUiHandle {
            addr,
            primary_store_path,
            shutdown,
            task,
            setup_worker,
            colocated,
        })
    }

    fn preset_store_path(preset: &impromptu_ui::Ui) -> Option<PathBuf> {
        (!preset.config.store_path.as_os_str().is_empty())
            .then(|| preset.config.store_path.clone())
    }

    pub(super) async fn run_colocated_ui_subcommand(
        preset: &impromptu_ui::Ui,
        store: Option<&Path>,
        cfg: Option<&Path>,
        args: &impromptu::UiCliArgs,
    ) -> Result<(), String> {
        let config_path = resolve_effective_cfg(preset, cfg);
        let cfg_ref = config_path.as_deref();
        let ui_cfg = impromptu_ui::settings::load_ui_config(cfg_ref)?;
        let bind = if args.bind == "127.0.0.1" {
            ui_cfg.bind.clone().unwrap_or_else(|| args.bind.clone())
        } else {
            args.bind.clone()
        };
        let port = if args.port == 7700 { ui_cfg.port.unwrap_or(args.port) } else { args.port };
        let base_path = impromptu_ui::settings::normalize_base_path(&ui_cfg.base_path)?;
        let cli_auth_token = args
            .auth_token_env
            .as_deref()
            .map(|v| impromptu::read_cli_token_from_env("--auth-token-env", v))
            .transpose()?;
        let auth_token = impromptu_ui::resolve_ui_auth_token(cli_auth_token.as_deref(), cfg_ref)?;
        let store_socket = std::env::var(impromptu_core::state::STORE_SOCKET_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let allow_remote = args.allow_remote || ui_cfg.allow_remote.unwrap_or(false);
        let allow_unauthenticated = args.no_auth || ui_cfg.allow_unauthenticated.unwrap_or(false);
        let device_auth = impromptu::store_server::resolve_colocated_device_auth(
            ui_cfg.device_auth,
            allow_unauthenticated,
            allow_remote,
            &bind,
            cfg_ref,
        )?;
        let launch = ColocatedUiLaunch {
            store: store.map(Path::to_path_buf),
            store_from_cli: store.is_some(),
            preset_store: preset_store_path(preset),
            store_socket: store_socket.clone(),
            config_path,
            bind,
            port,
            allow_remote,
            allow_unauthenticated,
            auth_token,
            device_auth,
            auth_dir: ui_cfg.auth_dir,
            base_path: base_path.clone(),
            public_url: ui_cfg.public_url,
            cors_origins: ui_cfg.cors_origins,
            trusted_proxies: ui_cfg.trusted_proxies.iter().map(ToString::to_string).collect(),
            ui_dir: ui_cfg.frontend_dir.as_deref().and_then(impromptu_core::config::resolve_path),
            ui_assets_root: ui_assets_root_from_env(),
            plugin_subdirs: preset.config.ui_assets_plugin_subdirs.clone(),
            live_reload: !args.no_hot_reload
                && (args.hot_reload || ui_cfg.hot_reload.unwrap_or(true)),
        };
        let shutdown = CancellationToken::new();
        let mut handle = start_colocated_ui(&launch, shutdown.clone()).await?;
        let _discovery_guard = impromptu::UiDiscoveryGuard::write(
            handle.primary_store_path.as_deref(),
            handle.addr,
            &base_path,
            store_socket.as_deref(),
        );
        *impromptu_core::lock_or_recover(&preset.addr) = Some(handle.addr);
        impromptu::arm_parent_death_watch(&shutdown);
        let sig_task = impromptu::runtime::spawn_signal_shutdown(&shutdown);
        println!("store-ui listening on http://{}", handle.addr);
        let _ = std::io::stdout().flush();
        let res = tokio::select! {
            _ = shutdown.cancelled() => handle.stop().await,
            joined = &mut handle.task => {
                shutdown.cancel();
                if let Some(worker) = handle.setup_worker.take() {
                    worker.abort();
                }
                handle.colocated.shutdown().await;
                joined.unwrap_or_else(|e| Err(format!("colocated UI server task failed: {e}")))
            }
        };
        sig_task.abort();
        let _ = sig_task.await;
        res
    }

    pub(super) async fn wire_colocated_ui(
        preset: &impromptu_ui::Ui,
        opts: impromptu::UiWireOpts<'_>,
        resolved_store: Option<&Path>,
        idle: bool,
        ctx: &mut impromptu_core::Context,
    ) -> Result<(bool, Option<Box<dyn impromptu::UiHandle>>), String> {
        let trusted = TrustedConfig::get_from(ctx);
        let cfg_p = impromptu_core::pkg::runtime::config_path(&trusted);
        let attached_store = resolved_store.or(opts.store);
        if let Some(sp) = attached_store {
            super::register_ui_context_with_host(preset, sp, cfg_p.as_deref(), opts.store_socket, ctx);
        }
        let is_child = impromptu::runtime::is_child_agent_process(&trusted);
        if is_child && opts.ui_port.is_none() {
            return Ok((false, None));
        }
        let config_path = resolve_effective_cfg(preset, cfg_p.as_deref());
        let cfg_ref = config_path.as_deref();
        let ui_cfg = impromptu_ui::settings::load_ui_config(cfg_ref)?;
        let auto_start = preset.is_auto_start();
        if !(auto_start || opts.ui || ui_cfg.enabled || opts.ui_port.is_some()) {
            return Ok((false, None));
        }
        let store_from_cli = opts.store.is_some() && attached_store == opts.store;
        let launch = if auto_start {
            let pc = &preset.config;
            ColocatedUiLaunch {
                store: attached_store.map(Path::to_path_buf),
                store_from_cli,
                preset_store: preset_store_path(preset),
                store_socket: opts.store_socket.map(Path::to_path_buf),
                config_path,
                bind: pc.bind.clone(),
                port: opts.ui_port.unwrap_or(pc.port),
                allow_remote: pc.allow_remote,
                allow_unauthenticated: pc.allow_unauthenticated,
                auth_token: pc.auth_token.clone(),
                device_auth: pc.device_auth,
                auth_dir: pc.auth_dir.clone(),
                base_path: impromptu_ui::settings::normalize_base_path(&pc.base_path)?,
                public_url: pc.public_url.clone(),
                cors_origins: pc.cors_origins.clone(),
                trusted_proxies: pc.trusted_proxies.iter().map(ToString::to_string).collect(),
                ui_dir: pc.frontend_dir.clone(),
                ui_assets_root: pc.ui_assets_root.clone(),
                plugin_subdirs: pc.ui_assets_plugin_subdirs.clone(),
                live_reload: false,
            }
        } else {
            let auth_token = impromptu_ui::resolve_ui_auth_token(None, cfg_ref)?;
            let bind = ui_cfg.bind.unwrap_or_else(|| "127.0.0.1".to_string());
            let allow_remote = ui_cfg.allow_remote.unwrap_or(false);
            let allow_unauthenticated = ui_cfg.allow_unauthenticated.unwrap_or(false);
            let device_auth = impromptu::store_server::resolve_colocated_device_auth(
                ui_cfg.device_auth,
                allow_unauthenticated,
                allow_remote,
                &bind,
                cfg_ref,
            )?;
            ColocatedUiLaunch {
                store: attached_store.map(Path::to_path_buf),
                store_from_cli,
                preset_store: preset_store_path(preset),
                store_socket: opts.store_socket.map(Path::to_path_buf),
                config_path,
                bind,
                port: opts.ui_port.or(ui_cfg.port).unwrap_or(7700),
                allow_remote,
                allow_unauthenticated,
                auth_token,
                device_auth,
                auth_dir: ui_cfg.auth_dir,
                base_path: impromptu_ui::settings::normalize_base_path(&ui_cfg.base_path)?,
                public_url: ui_cfg.public_url,
                cors_origins: ui_cfg.cors_origins,
                trusted_proxies: ui_cfg.trusted_proxies.iter().map(ToString::to_string).collect(),
                ui_dir: ui_cfg
                    .frontend_dir
                    .as_deref()
                    .and_then(impromptu_core::config::resolve_path),
                ui_assets_root: ui_assets_root_from_env(),
                plugin_subdirs: preset.config.ui_assets_plugin_subdirs.clone(),
                live_reload: false,
            }
        };
        if idle {
            let addr_slot = std::sync::Arc::clone(&preset.addr);
            let allow = opts.ui_port.is_some() || !is_child;
            ctx.source_with_ctx(move |_ac, _sink, stop| {
                let launch = launch.clone();
                let addr_slot = std::sync::Arc::clone(&addr_slot);
                async move {
                    if !allow {
                        return;
                    }
                    let handle = match start_colocated_ui(&launch, stop.child_token()).await {
                        Ok(h) => h,
                        Err(e) => {
                            eprintln!("[ui] failed to start server: {e}");
                            return;
                        }
                    };
                    *impromptu_core::lock_or_recover(&addr_slot) = Some(handle.addr);
                    stop.cancelled().await;
                    let _ = handle.stop().await;
                }
            });
            return Ok((true, None));
        }
        let handle = start_colocated_ui(&launch, ctx.cancel.child_token()).await?;
        *impromptu_core::lock_or_recover(&preset.addr) = Some(handle.addr);
        if attached_store.is_none() {
            if let Some(ref sp) = handle.primary_store_path {
                super::register_ui_context_with_host(preset, sp, cfg_p.as_deref(), opts.store_socket, ctx);
            }
        }
        Ok((false, Some(Box::new(handle) as Box<dyn impromptu::UiHandle>)))
    }
}
