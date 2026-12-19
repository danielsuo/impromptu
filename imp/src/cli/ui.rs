//! `imp ui {state, tools, call, schema, check, init-widget}` WebMCP relay, schema, and validation CLI.

mod check;
mod drive;
mod init;
mod v2;

pub use drive::UiCliError;

use super::OutputFormat;
use clap::Subcommand;
use drive::{DriveCallOpts, DriveStateOpts};
use impromptu_host::plugin::{
    CommandDecl, CommandDescriptor, LayoutDecl, LayoutDescriptor, ManifestCapabilities, WidgetDecl,
    WidgetDescriptor, WidgetMode,
};
use impromptu_host::schema_for;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const MAX_WIDGET_ASSET_BYTES: u64 = 2 * 1024 * 1024;
const WIDGET_FRAME_CSP_TEMPLATE: &str = "default-src 'none'; script-src 'nonce-__NONCE__' __ORIGIN__/assets/__HASH__/ui/ blob:; style-src 'unsafe-inline' __ORIGIN__/assets/__HASH__/ui/; img-src data: blob: __ORIGIN__/assets/__HASH__/ui/; font-src data: __ORIGIN__/assets/__HASH__/ui/; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'";

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    /// Snapshot the active UI tab's drivable state (`IMP_TURN_TOKEN` read from env, never argv).
    State {
        /// Target UI tab ID (required when multiple tabs are open).
        #[arg(long, visible_alias = "client")]
        tab: Option<String>,
        /// Optional pane ID filter.
        #[arg(long)]
        pane: Option<String>,
        /// Optional semantic node key filter.
        #[arg(long, conflicts_with = "target_ref")]
        key: Option<String>,
        /// Optional snapshot node ref filter.
        #[arg(long = "ref")]
        target_ref: Option<String>,
        /// Optional snapshot tree depth cap.
        #[arg(long)]
        depth: Option<u32>,
        /// Optional snapshot byte budget.
        #[arg(long)]
        max_bytes: Option<u32>,
        /// Optional pagination cursor.
        #[arg(long)]
        cursor: Option<String>,
        /// Optional request timeout in milliseconds.
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Optional UI server base URL (defaults to `IMP_UI_URL` or `http://127.0.0.1:7700`).
        #[arg(long)]
        url: Option<String>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// List projected active WebMCP tools (`<= 32`) with door, capabilities, and surface taint.
    Tools {
        /// Target UI tab ID (required when multiple tabs are open).
        #[arg(long, visible_alias = "client")]
        tab: Option<String>,
        /// Optional pane ID filter.
        #[arg(long)]
        pane: Option<String>,
        /// Optional request timeout in milliseconds.
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Optional UI server base URL (defaults to `IMP_UI_URL` or `http://127.0.0.1:7700`).
        #[arg(long)]
        url: Option<String>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Invoke a projected WebMCP tool through the authenticated server relay (`IMP_TURN_TOKEN` from env).
    Call {
        /// Tool or command name (e.g. `ui__inspect`, `swarm__post`).
        tool: String,
        /// Optional positional JSON object arguments.
        args: Option<String>,
        /// Optional named JSON object arguments (alternative to positional `[ARGS]`).
        #[arg(long = "args", conflicts_with = "args")]
        args_flag: Option<String>,
        /// Target UI tab ID (required when multiple tabs are open).
        #[arg(long, visible_alias = "client")]
        tab: Option<String>,
        /// Optional pane ID target.
        #[arg(long)]
        pane: Option<String>,
        /// Optional semantic target key.
        #[arg(long, conflicts_with = "target_ref")]
        key: Option<String>,
        /// Optional snapshot target ref.
        #[arg(long = "ref")]
        target_ref: Option<String>,
        /// Optional collection item key.
        #[arg(long)]
        item_key: Option<String>,
        /// Optional TOCTOU optimistic epoch guard (`E_STALE_TARGET` on mismatch).
        #[arg(long)]
        expect_epoch: Option<u64>,
        /// Optional atomic undo batch ID.
        #[arg(long)]
        batch: Option<String>,
        /// Optional request timeout in milliseconds (default `10000`, max `125000`).
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Optional UI server base URL (defaults to `IMP_UI_URL` or `http://127.0.0.1:7700`).
        #[arg(long)]
        url: Option<String>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Print the canonical declarative UI, layout (`*.layout.json`), and widget manifest schema.
    Schema {
        /// Optional schema section (`layout`, `widgets`, `capabilities`, `drive`, `frame`).
        #[arg(long)]
        section: Option<String>,
        /// Print machine-readable JSON Schema output.
        #[arg(long)]
        json: bool,
    },
    /// Deterministically validate `*.layout.json`, `widget.json`, `plugin.toml`, or widget assets.
    Check {
        /// Path to check (defaults to `~/.config/impromptu/ui`).
        path: Option<PathBuf>,
        /// Treat warnings and optional schema fields strictly as errors.
        #[arg(long)]
        strict: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Scaffold a minimal 2-tier `'sandboxed'`-by-default widget under `~/.config/impromptu/ui/widgets/` or `--dir`.
    InitWidget {
        /// Widget identifier (ASCII letter + alphanumeric, '-' or '_').
        name: String,
        /// Target directory to create (defaults to `~/.config/impromptu/ui/widgets/<name>`).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Optional plugin-owned Store table name to declare and subscribe to.
        #[arg(long)]
        table: Option<String>,
        /// Widget mode: `frame` (default sandboxed HTML + manifest) or `spec` (pure declarative JSON).
        #[arg(long)]
        mode: Option<String>,
        /// Overwrite existing scaffold files in place.
        #[arg(long)]
        force: bool,
    },
}

pub async fn run_ui_command_async(
    cmd: &UiCommand,
    store: Option<&Path>,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), UiCliError> {
    let is_json = |j: bool| j || fmt == OutputFormat::Json;
    let plain = |r: Result<(), String>| r.map_err(|message| UiCliError {
        code: "E_UI_CLI".into(), exit_code: 1, status: 0, body: Box::new(json!({ "ok": false, "error": message })), message, as_json: false,
    });
    match cmd {
        UiCommand::State { tab, pane, key, target_ref, depth, max_bytes, cursor, timeout_ms, url, json } => {
            drive::cmd_state(DriveStateOpts {
                tab: tab.as_deref(), pane: pane.as_deref(), key: key.as_deref(), target_ref: target_ref.as_deref(),
                depth: *depth, max_bytes: *max_bytes, cursor: cursor.as_deref(), url: url.as_deref(),
                store, timeout_ms: *timeout_ms, as_json: is_json(*json),
            }).await
        }
        UiCommand::Tools { tab, pane, timeout_ms, url, json } => {
            drive::cmd_tools(tab.as_deref(), pane.as_deref(), url.as_deref(), store, *timeout_ms, is_json(*json)).await
        }
        UiCommand::Call { tool, args, args_flag, tab, pane, key, target_ref, item_key, expect_epoch, batch, timeout_ms, url, json } => {
            drive::cmd_call(DriveCallOpts {
                tool, raw_args: args.as_deref().or(args_flag.as_deref()), tab: tab.as_deref(), pane: pane.as_deref(),
                key: key.as_deref(), target_ref: target_ref.as_deref(), item_key: item_key.as_deref(),
                expect_epoch: *expect_epoch, batch: batch.as_deref(), timeout_ms: *timeout_ms,
                url: url.as_deref(), store, as_json: is_json(*json),
            }).await
        }
        UiCommand::Schema { section, json: _ } => plain(cmd_schema(section.as_deref())),
        UiCommand::Check { path, strict, json } => {
            let target = path.clone().unwrap_or_else(init::default_user_ui_dir);
            plain(check::cmd_check(&target, cfg, *strict, is_json(*json)))
        }
        UiCommand::InitWidget { name, dir, table, mode, force } => {
            plain(init::cmd_init_widget(name, dir.as_deref(), table.as_deref(), mode.as_deref(), *force))
        }
    }
}

pub fn run_ui_command(
    cmd: &UiCommand,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    match cmd {
        UiCommand::Schema { section, json: _ } => cmd_schema(section.as_deref()),
        UiCommand::Check { path, strict, json } => {
            let target = path.clone().unwrap_or_else(init::default_user_ui_dir);
            check::cmd_check(&target, cfg, *strict, *json || fmt == OutputFormat::Json)
        }
        UiCommand::InitWidget { name, dir, table, mode, force } => {
            init::cmd_init_widget(name, dir.as_deref(), table.as_deref(), mode.as_deref(), *force)
        }
        UiCommand::State { .. } | UiCommand::Tools { .. } | UiCommand::Call { .. } => {
            let run = || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?
                    .block_on(run_ui_command_async(cmd, None, cfg, fmt))
                    .map_err(|e| format!("[{}] {}", e.code, e.message))
            };
            if tokio::runtime::Handle::try_current().is_ok() {
                std::thread::scope(|s| s.spawn(run).join().unwrap_or_else(|_| Err("ui drive worker panicked".into())))
            } else {
                run()
            }
        }
    }
}

pub fn ui_schema_json() -> Value {
    let mut base = json!({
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
            "description": "Declarative pane specification used in workbench layout panes and plugin widgets.",
            "widget_decl_schema": schema_for::<WidgetDecl>(),
            "window_pane_fields": ["id", "kind", "title", "spec", "store_id", "node_ids", "workflow"],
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
                "@imp/theme", "@imp/theme/", "@imp/components/",
                "@imp/core/transport", "@imp/core/motion", "@imp/core/doors",
                "@imp/core/format", "@imp/core/reactive", "@imp/core/focus"
            ],
            "theme_tokens": [
                "--imp-bg", "--imp-surface-1", "--imp-surface-2",
                "--imp-border", "--imp-fg", "--imp-fg-muted",
                "--imp-accent", "--imp-accent-fg", "--imp-ok", "--imp-warn", "--imp-danger",
                "--imp-fs-sm", "--imp-fs-xs", "--imp-font-sans", "--imp-font-mono",
                "--imp-radius-md", "--imp-radius-sm"
            ]
        }
    });
    if let (Some(dst), Value::Object(extra)) = (base.as_object_mut(), v2::v2_schema_sections()) {
        dst.extend(extra);
    }
    base
}

fn cmd_schema(section: Option<&str>) -> Result<(), String> {
    let full = ui_schema_json();
    let schema = match section.map(str::trim).filter(|s| !s.is_empty()) {
        None => full,
        Some(sec) => {
            let key = match sec {
                "layout" => "layout_document",
                "widgets" => "widget_manifest",
                "capabilities" => "capability_manifest",
                "drive" => "ui_drive",
                "frame" => "widget_frame",
                "commands" => "command_decl",
                other => other,
            };
            full.get(key).cloned().ok_or_else(|| format!("unknown schema section '{sec}'"))?
        }
    };
    let out = serde_json::to_string_pretty(&schema).map_err(|e| e.to_string())?;
    println!("{out}");
    Ok(())
}
