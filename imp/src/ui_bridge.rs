//! Binary-only adapter wiring [`impromptu_ui::Ui`] into `imp` without coupling the `impromptu` lib.

use impromptu::widgets::{
    PairCreateOutput, PairCreateRequest, PairRevokeOutput, PairScope, PairedDeviceSummary,
};
use impromptu_turn::ContextTurnExt;
use std::any::Any;
use std::path::{Path, PathBuf};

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

fn with_default_oss_update_checker(
    mut ui: impromptu_ui::Ui,
    cfg: Option<&Path>,
) -> Result<impromptu_ui::Ui, String> {
    let upgrade_cfg = impromptu_ui::upgrade::ui_upgrade_config(cfg)?;
    if let Some(checker) = impromptu_ui::upgrade::default_oss_update_checker(&upgrade_cfg) {
        ui = ui.with_update_checker(checker);
    }
    Ok(ui.with_upgrade_config(upgrade_cfg))
}

struct EmbeddedUiHandle(impromptu_ui::ServerHandle);

#[async_trait::async_trait]
impl impromptu::UiHandle for EmbeddedUiHandle {
    async fn shutdown(self: Box<Self>) {
        self.0.shutdown().await;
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
            device_auth_enabled: ui_cfg.device_auth.unwrap_or(false),
            public_url: ui_cfg.public_url,
        })
    }

    fn pair_list(
        &self,
        config_path: Option<&Path>,
        store_paths: &[PathBuf],
    ) -> Result<Vec<PairedDeviceSummary>, String> {
        let store_refs: Vec<&Path> = store_paths.iter().map(PathBuf::as_path).collect();
        let (offline, _) =
            impromptu_ui::tailscale::open_offline_device_store_for_config(config_path, &store_refs)?;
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
        let (offline, _) =
            impromptu_ui::tailscale::open_offline_device_store_for_config(config_path, &store_refs)?;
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

    fn render_qr_terminal(&self, payload: &str) -> Result<String, String> {
        let matrix = impromptu_ui::tailscale::encode_qr(payload)?;
        Ok(impromptu_ui::tailscale::render_qr_terminal(&matrix))
    }

    async fn run_subcommand(
        &self,
        store: Option<&Path>,
        cfg: Option<&Path>,
        has_br: bool,
        args: impromptu::UiCliArgs,
    ) -> Result<(), String> {
        let preset = with_default_oss_update_checker(self.0.clone(), cfg)?;
        impromptu_ui::Ui::run_subcommand(
            store,
            cfg,
            has_br,
            impromptu_ui::UiServeArgs {
                bind: args.bind,
                port: args.port,
                allow_remote: args.allow_remote,
                no_auth: args.no_auth,
                auth_token: args.auth_token,
                stale_secs: args.stale_secs,
                hot_reload: args.hot_reload,
                no_hot_reload: args.no_hot_reload,
                watch_exe: args.watch_exe,
                reexec_args_json: args.reexec_args_json,
            },
            Some(preset),
        )
        .await
    }

    async fn wire(
        &self,
        opts: impromptu::UiWireOpts<'_>,
        resolved_store: Option<&Path>,
        idle: bool,
        ctx: &mut impromptu_core::Context,
    ) -> Result<(bool, Option<Box<dyn impromptu::UiHandle>>), String> {
        let cfg_p = impromptu_core::config::config_path(&ctx.trusted());
        let ui_enabled = opts.ui
            || opts.ui_port.is_some()
            || (!impromptu_core::config::is_child_agent_process(&ctx.trusted())
                && impromptu_ui::settings::is_ui_enabled(cfg_p.as_deref())?);
        let ui = if ui_enabled {
            with_default_oss_update_checker(self.0.clone(), cfg_p.as_deref())?
        } else {
            self.0.clone()
        };
        let (bg, srv) = ui
            .wire_with_opts(
                impromptu_ui::UiWireOpts {
                    ui: opts.ui,
                    ui_port: opts.ui_port,
                    store: opts.store,
                    store_socket: opts.store_socket,
                    builtin_plugin_roots: opts.builtin_plugin_roots,
                },
                resolved_store,
                idle,
                ctx,
            )
            .await?;
        Ok((bg, srv.map(|h| Box::new(EmbeddedUiHandle(h)) as Box<dyn impromptu::UiHandle>)))
    }
}
