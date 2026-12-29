//! Standalone stateless `impromptu-ui` static PWA host binary (`StaticUiHost`).

use axum::body::Bytes;
use clap::Parser;
use impromptu_ui::asset_pack::embedded_asset_manifest;
use impromptu_ui::settings::{normalize_base_path, IpCidr};
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost, StoreEndpoint};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::TcpListener;

#[derive(Parser, Debug)]
#[command(name = "impromptu-ui", about = "Stateless Impromptu static PWA host")]
struct Cli {
    /// Bind address (`HOST:PORT`); overrides `--bind` and `--port`.
    #[arg(long, value_name = "ADDR")]
    listen: Option<String>,
    #[arg(long, default_value = "127.0.0.1")]
    bind: String,
    #[arg(long, default_value_t = 7700)]
    port: u16,
    /// Optional directory-backed UI asset root.
    #[arg(long, value_name = "DIR")]
    ui_dir: Option<PathBuf>,
    /// URL subpath prefix (e.g. `/imp`).
    #[arg(long, default_value = "")]
    base_path: String,
    /// Declarative store endpoint `ID=URL` (repeatable).
    #[arg(long = "store", value_name = "ID=URL")]
    stores: Vec<String>,
    /// Same-origin proxied store upstream `ID=URL` (repeatable).
    #[arg(long = "proxy-store", value_name = "ID=URL")]
    proxy_stores: Vec<String>,
    /// Default store ID advertised in `/config.json`.
    #[arg(long, value_name = "ID")]
    default_store: Option<String>,
    /// Additional allowed store origin for CSP `connect-src` (repeatable).
    #[arg(long = "allow-store-origin", value_name = "ORIGIN")]
    allowed_store_origins: Vec<String>,
    /// Allow connecting to any `https://` store origin in CSP.
    #[arg(long)]
    allow_any_https_store: bool,
    /// Trusted immediate reverse-proxy CIDR (repeatable).
    #[arg(long = "trusted-proxy", value_name = "CIDR")]
    trusted_proxies: Vec<String>,
}

fn parse_store_kv(raw: &str) -> Result<(String, String), String> {
    let (id, url) = raw
        .split_once('=')
        .ok_or_else(|| format!("expected ID=URL store spec, got '{raw}'"))?;
    let id = id.trim();
    let url = url.trim();
    if id.is_empty() || url.is_empty() {
        return Err(format!("store ID and URL must be non-empty in '{raw}'"));
    }
    Ok((id.to_string(), url.to_string()))
}

fn build_shell_html(hash: &str, has_shell_boot: bool, base_path: &str) -> String {
    let boot_js = if has_shell_boot { "ui/shell_boot.js" } else { "ui/boot.js" };
    format!(
        "<!doctype html>\n\
<html lang=\"en\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content\">\n\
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

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<(), String> {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    impromptu_ui::set_build_version(option_env!("IMP_UI_BUILD_VERSION"));
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        impromptu_ui::build_version(),
    ) {
        return Ok(());
    }
    let cli = Cli::parse();
    let base_path = normalize_base_path(&cli.base_path)?;
    let manifest = embedded_asset_manifest();
    let hash = manifest.asset_manifest_hash.clone();
    let trusted_proxies = cli
        .trusted_proxies
        .iter()
        .map(|raw| raw.parse::<IpCidr>().map_err(|e| format!("invalid CIDR '{raw}': {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let mut cfg = StaticUiConfig {
        base_path: base_path.clone(),
        ui_dir: cli.ui_dir,
        default_store: cli.default_store,
        allowed_store_origins: cli.allowed_store_origins,
        allow_any_https_store: cli.allow_any_https_store,
        ui_version: manifest.ui_version.clone(),
        asset_manifest_hash: hash.clone(),
        trusted_proxies,
        ..StaticUiConfig::default()
    };
    for raw in &cli.stores {
        let (id, url) = parse_store_kv(raw)?;
        cfg.default_stores.push(StoreEndpoint { id, url, label: None, proxied: false });
    }
    for raw in &cli.proxy_stores {
        let (id, url) = parse_store_kv(raw)?;
        let parsed =
            reqwest::Url::parse(&url).map_err(|e| format!("invalid proxy store '{id}' URL: {e}"))?;
        cfg.proxy_stores.insert(id, parsed);
    }
    let has_shell_boot = (impromptu_ui_assets::lookup_asset)("ui/shell_boot.js").is_some();
    let shell_html = Bytes::from(build_shell_html(&hash, has_shell_boot, &base_path));
    let mut builder = StaticUiHost::builder(cfg)
        .embedded_asset("index.html", shell_html.clone())
        .embedded_asset("shell.html", shell_html)
        .embedded_asset("sw.js", Bytes::from_static(impromptu_ui_assets::SW_JS));
    for idx in 0..impromptu_ui_assets::asset_count() {
        if let Some((path, bytes)) = impromptu_ui_assets::asset_at(idx) {
            builder = builder
                .embedded_asset(format!("assets/{hash}/{path}"), Bytes::from_static(bytes))
                .embedded_asset(format!("assets/{path}"), Bytes::from_static(bytes));
        }
    }
    let host = builder.build().map_err(|e| e.to_string())?;
    let bind_addr = cli.listen.unwrap_or_else(|| {
        if cli.bind.contains(':') && !cli.bind.starts_with('[') {
            format!("[{}]:{}", cli.bind, cli.port)
        } else {
            format!("{}:{}", cli.bind, cli.port)
        }
    });
    let listener = TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| format!("failed to bind {bind_addr}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| format!("local_addr: {e}"))?;
    println!("http://{addr}{base_path}");
    let _ = std::io::stdout().flush();
    axum::serve(listener, host.router().into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("impromptu-ui server error: {e}"))
}
