//! `imp ui {schema, check, init-widget}` widget authoring, schema, and static validation CLI.

mod check;
mod init;

use super::OutputFormat;
use clap::Subcommand;
use impromptu_host::plugin::{
    CommandDecl, CommandDescriptor, LayoutDecl, LayoutDescriptor, ManifestCapabilities, WidgetDecl,
    WidgetDescriptor, WidgetMode,
};
use impromptu_host::schema_for;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const MAX_WIDGET_ASSET_BYTES: u64 = 2 * 1024 * 1024;
const WIDGET_FRAME_CSP_TEMPLATE: &str = "default-src 'none'; script-src 'nonce-__NONCE__' blob:; style-src 'unsafe-inline'; img-src data: blob:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'";

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    /// Print the authoritative declarative UI widget, layout (.tmux / PaneSpec), and /widget_frame SDK schema.
    Schema {
        /// Print machine-readable JSON Schema output.
        #[arg(long)]
        json: bool,
    },
    /// Statically validate a widget HTML/JS asset, plugin.toml manifest, or plugin directory.
    Check {
        /// Path to a widget plugin directory, plugin.toml, or standalone widget HTML/JS file.
        path: PathBuf,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Scaffold a minimal runnable, theme-reactive, CSP-safe widget plugin bundle.
    InitWidget {
        /// Widget and plugin identifier (alphanumeric, '-' or '_').
        name: String,
        /// Target directory to create (defaults to ./<name>).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Optional plugin-owned Store table name to declare and subscribe to.
        #[arg(long)]
        table: Option<String>,
    },
}

pub fn run_ui_command(
    cmd: &UiCommand,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    match cmd {
        UiCommand::Schema { json } => cmd_schema(*json || fmt == OutputFormat::Json),
        UiCommand::Check { path, json } => {
            check::cmd_check(path, cfg, *json || fmt == OutputFormat::Json)
        }
        UiCommand::InitWidget { name, dir, table } => {
            init::cmd_init_widget(name, dir.as_deref(), table.as_deref())
        }
    }
}

pub fn ui_schema_json() -> Value {
    json!({
        "schema_version": 1,
        "widget_decl": schema_for::<WidgetDecl>(),
        "widget_descriptor": schema_for::<WidgetDescriptor>(),
        "widget_mode": schema_for::<WidgetMode>(),
        "layout_decl": schema_for::<LayoutDecl>(),
        "layout_descriptor": schema_for::<LayoutDescriptor>(),
        "command_decl": schema_for::<CommandDecl>(),
        "command_descriptor": schema_for::<CommandDescriptor>(),
        "manifest_capabilities": schema_for::<ManifestCapabilities>(),
        "pane_spec": {
            "description": "Pane specification used in .tmux layouts and /api/windows pane objects.",
            "widget_decl_schema": schema_for::<WidgetDecl>(),
            "window_pane_fields": ["id", "kind", "title", "spec", "store_id", "node_ids", "workflow"],
            "tmux_layout_commands": [
                "new-session", "switch-client", "rename-session", "kill-session",
                "new-window", "select-window", "rename-window", "kill-window",
                "split-window", "select-pane", "resize-pane", "select-layout",
                "swap-pane", "kill-pane", "set-pane", "set-pane-spec",
                "display-popup", "close-popup", "display-floating", "close-floating",
                "display-message", "clone-window", "bind-key", "unbind-key"
            ],
            "tmux_layout_kinds": [
                "even-horizontal", "even-vertical", "main-vertical", "main-horizontal", "tiled"
            ]
        },
        "widget_frame": {
            "route": "/widget_frame",
            "csp": WIDGET_FRAME_CSP_TEMPLATE,
            "max_asset_bytes": MAX_WIDGET_ASSET_BYTES,
            "sdk_global": "window.IMP_WIDGET",
            "methods": {
                "action": "action(cmd: string, payload?: object) => Promise<{ok, data?, error?}>",
                "confirmOneWay": "confirmOneWay(req: object) => Promise<{ok, data?, error?}>",
                "emit": "emit(kind: string, payload?: object) => void",
                "store": "store(action?: string, params?: object) => Promise<object> | Record<string, any[]>",
                "table": "table(name: string) => any[]",
                "getState": "getState() => object",
                "setState": "setState(patch: object) => void",
                "onTheme": "onTheme(cb: (theme: 'light' | 'dark') => void) => () => void",
                "onUpdate": "onUpdate(cb: (ev: {type, tables, event?}) => void) => () => void"
            },
            "dom_events": ["imp-widget-theme", "imp-widget-store", "imp-widget-event"],
            "post_message_types": [
                "widget.ready", "widget.init", "widget.theme", "widget.store",
                "widget.event", "widget.action", "widget.action_result", "widget.emit",
                "widget.store_rpc", "widget.resize", "widget.error", "widget.csp_violation"
            ],
            "importmap_modules": [
                "@imp/tokens.css", "@imp/components", "@imp/motion", "@imp/store", "@imp/doors"
            ],
            "theme_tokens": [
                "--imp-surface-canvas", "--imp-surface-low", "--imp-surface-base",
                "--imp-surface-high", "--imp-outline", "--imp-fs-sm", "--imp-fs-xs",
                "--imp-font-sans", "--imp-font-mono", "--imp-radius-md", "--imp-radius-pill",
                "--bg", "--surface", "--soft", "--bd", "--fg", "--muted",
                "--accent", "--ok", "--warn", "--bad",
                "--sd-bg", "--sd-card", "--sd-soft", "--sd-fg", "--sd-muted",
                "--sd-accent", "--sd-working", "--sd-waiting", "--sd-bad", "--sd-bd"
            ]
        }
    })
}

fn cmd_schema(as_json: bool) -> Result<(), String> {
    let schema = ui_schema_json();
    if as_json {
        let out = serde_json::to_string_pretty(&schema).map_err(|e| e.to_string())?;
        println!("{out}");
        return Ok(());
    }
    println!("Impromptu Declarative UI & /widget_frame SDK Schema (v1)");
    println!("Widget modes: module (.js/.mjs), iframe (.html/.htm or safe url), spec (.json/.jsonc/.toml or inline spec)");
    println!("Layout files: .tmux scripts (new-window, split-window, set-pane, set-pane-spec, display-floating, ...)");
    println!("Sandbox route: /widget_frame");
    println!("CSP: {WIDGET_FRAME_CSP_TEMPLATE}");
    println!("Bridge API: window.IMP_WIDGET.{{action, confirmOneWay, emit, store, table, getState, setState, onTheme, onUpdate}}");
    println!("Importmap SDK: @imp/{{tokens.css, components, motion, store, doors}}");
    println!("Pass `imp ui schema --json` for the complete JSON Schema.");
    Ok(())
}
