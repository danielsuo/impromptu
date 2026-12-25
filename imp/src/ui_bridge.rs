//! Binary-only adapter wiring [`impromptu_ui::Ui`] into `imp` without coupling the `impromptu` lib.

use impromptu_turn::ContextTurnExt;
use std::any::Any;
use std::path::Path;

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
