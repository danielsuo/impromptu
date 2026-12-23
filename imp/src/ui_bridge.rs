//! Binary-only adapter wiring [`impromptu_ui::Ui`] into `imp` without coupling the `impromptu` lib.

use std::any::Any;
use std::path::Path;

pub struct EmbeddedUi(pub impromptu_ui::Ui);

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
            Some(self.0.clone()),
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
        let (bg, srv) = self
            .0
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
