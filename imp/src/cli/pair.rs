//! `imp pair` CLI (`create`, `list`, `revoke`) delegating offline device auth and ISO/IEC 18004
//! QR rendering to [`crate::UiBackend`] so `impromptu` lib stays decoupled from `impromptu_ui`.

use crate::cli::OutputFormat;
use crate::widgets::{PairCreateOutput, PairCreateRequest, PairScope, UiBackend};
use clap::{Args, Subcommand, ValueEnum};
use impromptu_core::config::{resolve_config_path, resolve_path, state_dir};
use impromptu_store::{human_caller, is_memory_target, is_remote_store_target};
use serde_json::json;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const DEFAULT_PAIR_TTL_SECS: u64 = 300;

#[derive(ValueEnum, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PairScopeArg {
    #[default]
    #[value(name = "owner")]
    Owner,
    #[value(name = "read-only", alias = "read_only")]
    ReadOnly,
}

impl From<PairScopeArg> for PairScope {
    fn from(arg: PairScopeArg) -> Self {
        match arg {
            PairScopeArg::Owner => Self::Owner,
            PairScopeArg::ReadOnly => Self::ReadOnly,
        }
    }
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct PairArgs {
    #[command(subcommand)]
    pub command: Option<PairSubcommand>,
    /// Authorization scope granted to the paired device (`owner` or `read-only`).
    #[arg(long, value_enum, default_value_t = PairScopeArg::Owner)]
    pub scope: PairScopeArg,
    /// Pairing code validity in seconds (1..=3600; default 300).
    #[arg(long, default_value_t = DEFAULT_PAIR_TTL_SECS, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub ttl: u64,
    /// Optional friendly label for the paired device (e.g. "iPhone").
    #[arg(long, value_name = "NAME")]
    pub label: Option<String>,
    /// Encode a native `impromptu://pair?v=1&...` URI in the QR code instead of the unified `/pair#code=` web URL.
    #[arg(long = "native-qr")]
    pub native_qr: bool,
    /// Force rendering the UTF-8 half-block QR code even when stdout is not a TTY.
    #[arg(long)]
    pub qr: bool,
    /// Open the local loopback `/pair` page in a desktop browser (never passes secrets in argv or query strings).
    #[arg(long)]
    pub open: bool,
    /// Print machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

impl Default for PairArgs {
    fn default() -> Self {
        Self {
            command: None,
            scope: PairScopeArg::Owner,
            ttl: DEFAULT_PAIR_TTL_SECS,
            label: None,
            native_qr: false,
            qr: false,
            open: false,
            json: false,
        }
    }
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum PairSubcommand {
    /// List paired devices (active and revoked) from `<auth_dir>/devices.db`.
    List {
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Revoke one paired device by ID or all active paired devices (`--all`).
    Revoke {
        /// Device ID to revoke (e.g. `dev_...`).
        #[arg(value_name = "DEVICE_ID", required_unless_present = "all", conflicts_with = "all")]
        device_id: Option<String>,
        /// Revoke every currently active paired device.
        #[arg(long, conflicts_with = "device_id")]
        all: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

/// Resolves all candidate on-disk SQLite store paths so `auth_dir` containment stays fail-closed.
pub(crate) fn collect_store_paths(cfg: Option<&Path>, explicit_store: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let push_if_local = |out: &mut Vec<PathBuf>, p: PathBuf| {
        let s = p.to_string_lossy();
        if !s.trim().is_empty() && !is_memory_target(&s) && !is_remote_store_target(&s) && !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(s) = explicit_store {
        push_if_local(&mut paths, s.to_path_buf());
    }
    if let Some(cfg_path) = resolve_config_path(cfg).filter(|p| p.is_file()) {
        if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
            if let Ok(doc) = toml::from_str::<toml::Value>(&raw) {
                if let Some(sp) = doc
                    .get("store")
                    .and_then(|s| s.get("path"))
                    .and_then(toml::Value::as_str)
                {
                    if let Some(resolved) = resolve_path(sp) {
                        push_if_local(&mut paths, resolved);
                    }
                }
                if let Some(stores_tbl) = doc.get("stores").and_then(toml::Value::as_table) {
                    for entry in stores_tbl.values() {
                        if let Some(sp) = entry.get("path").and_then(toml::Value::as_str) {
                            if let Some(resolved) = resolve_path(sp) {
                                push_if_local(&mut paths, resolved);
                            }
                        }
                    }
                }
            }
        }
    }
    push_if_local(&mut paths, state_dir().join("store.db"));
    paths
}

pub(crate) fn format_ttl_human(secs: u64) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(|cand| crate::cli::setup::is_executable_file(cand))
}

fn open_local_pair_page(local_base_url: &str) -> Result<String, String> {
    let clean_base = local_base_url.trim_end_matches('/');
    let pair_page = format!("{clean_base}/pair");
    debug_assert!(!pair_page.contains("#code=") && !pair_page.contains("?code="));

    let (opener_name, need_gui_env) = if cfg!(target_os = "macos") {
        ("open", false)
    } else {
        ("xdg-open", true)
    };
    if need_gui_env {
        let has_gui = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if !has_gui {
            return Err(format!(
                "no desktop display (DISPLAY/WAYLAND_DISPLAY) available for --open; open {pair_page} manually and enter the 8-character code"
            ));
        }
    }
    let Some(opener) = find_in_path(opener_name) else {
        return Err(format!(
            "browser opener '{opener_name}' was not found in PATH; open {pair_page} manually and enter the 8-character code"
        ));
    };
    let status = Command::new(&opener)
        .arg(&pair_page)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| {
            format!("failed to launch '{opener_name}' for {pair_page}: {e}; open {pair_page} manually")
        })?;
    if !status.success() {
        return Err(format!(
            "'{opener_name}' exited with status {status}; open {pair_page} manually and enter the 8-character code"
        ));
    }
    Ok(pair_page)
}

/// Renders the human-readable pairing card (with optional UTF-8 half-block QR).
pub(crate) fn render_pair_card_text(
    out: &PairCreateOutput,
    qr_rendered: Option<&str>,
    tailnet_name: Option<&str>,
    opened_url: Option<&str>,
    qr_suppressed_non_tty: bool,
) -> String {
    let mut buf = String::new();
    let tailnet_label = tailnet_name.unwrap_or("your tailnet");
    if out.base_url.starts_with("https://") {
        buf.push_str(&format!(
            "1. On your phone, install Tailscale and sign in to {tailnet_label}.\n"
        ));
    } else {
        buf.push_str(
            "1. For remote phone access over private HTTPS, run 'imp setup tailscale' (and install Tailscale on your phone).\n",
        );
    }
    if let Some(qr) = qr_rendered {
        buf.push_str("2. Scan this QR code with your phone camera or the Impromptu app:\n\n");
        buf.push_str(qr);
        if !qr.ends_with('\n') {
            buf.push('\n');
        }
        buf.push('\n');
    } else if qr_suppressed_non_tty {
        buf.push_str("2. Terminal QR suppressed (stdout is not a TTY; pass --qr to render).\n");
    }
    let scope_list: Vec<&str> = out.scopes.iter().map(|s| s.as_str()).collect();
    buf.push_str(&format!("Server URL: {}\n", out.base_url));
    buf.push_str(&format!("Pair page:  {}/pair\n", out.base_url.trim_end_matches('/')));
    buf.push_str(&format!("Short code: {}\n", out.code));
    buf.push_str(&format!(
        "Scope:      {} (expires in {}; single use)\n",
        scope_list.join(", "),
        format_ttl_human(out.expires_in)
    ));
    if let Some(ref lbl) = out.label {
        buf.push_str(&format!("Label:      {lbl}\n"));
    }
    if let Some(url) = opened_url {
        buf.push_str(&format!(
            "Opened local browser at {url} — enter short code {} to sign in.\n",
            out.code
        ));
    }
    buf
}

pub(crate) fn select_qr_payload(out: &PairCreateOutput, native_qr: bool) -> (Option<&str>, &'static str) {
    if native_qr {
        (out.qr_uri.as_deref(), "native")
    } else if let Some(ref web) = out.web_pair_url {
        (Some(web.as_str()), "web")
    } else {
        (out.qr_uri.as_deref(), "native")
    }
}

/// Options passed to [`create_and_render_pairing`].
pub(crate) struct PairRenderOpts<'a> {
    pub cfg: Option<&'a Path>,
    pub store: Option<&'a Path>,
    pub principal: Option<&'a str>,
    pub args: &'a PairArgs,
    pub base_url_override: Option<String>,
    pub tailnet_name: Option<&'a str>,
    pub as_json: bool,
}

/// Mints a pairing offer via `ui` and prints the formatted pairing card or JSON payload.
pub(crate) fn create_and_render_pairing(
    ui: &dyn UiBackend,
    opts: PairRenderOpts<'_>,
) -> Result<PairCreateOutput, String> {
    let PairRenderOpts {
        cfg,
        store,
        principal,
        args,
        base_url_override,
        tailnet_name,
        as_json,
    } = opts;
    let store_paths = collect_store_paths(cfg, store);
    let effective_principal = principal
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| human_caller().principal);
    let out = ui.pair_create(PairCreateRequest {
        config_path: resolve_config_path(cfg),
        store_paths,
        principal: effective_principal,
        scope: args.scope.into(),
        ttl_secs: args.ttl,
        label: args.label.clone(),
        base_url_override,
    })?;

    let (qr_payload, qr_kind) = select_qr_payload(&out, args.native_qr);
    let is_tty = std::io::stdout().is_terminal();
    let should_render_qr = !as_json && (args.qr || is_tty);
    let qr_rendered = if should_render_qr {
        match qr_payload {
            Some(payload) => Some(ui.render_qr_terminal(payload)?),
            None => None,
        }
    } else {
        None
    };

    let mut opened_url: Option<String> = None;
    let mut open_err: Option<String> = None;
    if args.open {
        match open_local_pair_page(&out.local_base_url) {
            Ok(url) => opened_url = Some(url),
            Err(e) => open_err = Some(e),
        }
    }

    if as_json {
        let payload = json!({
            "ok": open_err.is_none(),
            "pairing_id": out.pairing_id,
            "code": out.code,
            "qr_code": out.qr_code,
            "qr_uri": out.qr_uri,
            "web_pair_url": out.web_pair_url,
            "qr_payload_kind": qr_kind,
            "base_url": out.base_url,
            "local_pair_url": format!("{}/pair", out.local_base_url.trim_end_matches('/')),
            "instance_id": out.instance_id,
            "principal": out.principal,
            "scopes": out.scopes,
            "label": out.label,
            "expires_in": out.expires_in,
            "expires_at_ms": out.expires_at_ms,
            "device_auth_enabled": out.device_auth_enabled,
            "opened_url": opened_url,
            "error": open_err,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
        );
    } else {
        if !out.device_auth_enabled {
            eprintln!(
                "[imp-pair] note: [ui].device_auth is not enabled in config.toml; enable device_auth = true (or run 'imp setup tailscale') so imp ui accepts paired devices."
            );
        }
        let card = render_pair_card_text(
            &out,
            qr_rendered.as_deref(),
            tailnet_name,
            opened_url.as_deref(),
            !should_render_qr,
        );
        print!("{card}");
    }

    if let Some(err) = open_err {
        return Err(err);
    }
    Ok(out)
}

pub fn run_pair_command(
    args: &PairArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    fmt: OutputFormat,
    ui: Option<&dyn UiBackend>,
) -> Result<(), String> {
    let Some(ui_backend) = ui else {
        return Err(
            "UI backend is not attached; device pairing requires a UiBackend (run via the `imp` binary)"
                .into(),
        );
    };
    let cfg_path = resolve_config_path(cfg);
    let store_paths = collect_store_paths(cfg, store);

    match &args.command {
        None => {
            let as_json = args.json || fmt == OutputFormat::Json;
            create_and_render_pairing(
                ui_backend,
                PairRenderOpts {
                    cfg,
                    store,
                    principal,
                    args,
                    base_url_override: None,
                    tailnet_name: None,
                    as_json,
                },
            )?;
            Ok(())
        }
        Some(PairSubcommand::List { json }) => {
            let as_json = *json || args.json || fmt == OutputFormat::Json;
            let devices = ui_backend.pair_list(cfg_path.as_deref(), &store_paths)?;
            if as_json {
                let payload = json!({ "ok": true, "devices": devices });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
                );
                return Ok(());
            }
            if devices.is_empty() {
                println!("No paired devices found.");
                return Ok(());
            }
            for dev in &devices {
                let status = if dev.revoked_at_ms.is_some() { "revoked" } else { "active" };
                let scopes: Vec<&str> = dev.scopes.iter().map(|s| s.as_str()).collect();
                let platform = dev.platform.as_deref().unwrap_or("-");
                let ts_login = dev
                    .tailscale_login
                    .as_deref()
                    .map(|l| format!(" ts={l}"))
                    .unwrap_or_default();
                println!(
                    "{}  {:<7}  {:<9}  {:<12}  {}{}",
                    dev.device_id,
                    status,
                    scopes.join(","),
                    platform,
                    dev.label,
                    ts_login
                );
            }
            Ok(())
        }
        Some(PairSubcommand::Revoke { device_id, all, json }) => {
            let as_json = *json || args.json || fmt == OutputFormat::Json;
            let res = ui_backend.pair_revoke(
                cfg_path.as_deref(),
                &store_paths,
                device_id.as_deref(),
                *all,
            )?;
            if as_json {
                let payload = json!({
                    "ok": true,
                    "device_id": res.device_id,
                    "all": res.all,
                    "already_revoked": res.already_revoked,
                    "revoked_count": res.revoked_count,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
                );
                return Ok(());
            }
            if res.all {
                if res.revoked_count == 0 {
                    println!("No active paired devices to revoke.");
                } else {
                    println!("Revoked {} active paired device(s).", res.revoked_count);
                }
            } else if let Some(ref id) = res.device_id {
                if res.already_revoked {
                    println!("Device {id} was already revoked.");
                } else {
                    println!("Revoked device {id}.");
                }
            }
            Ok(())
        }
    }
}
