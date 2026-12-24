//! CLI for generating and verifying the mobile Sudoku `demo.sqlite` fixture,
//! signing/verifying content-hashed `ui-bundle-manifest.json` packs, and serving
//! the exact embedded Demo Mode runtime over `127.0.0.1` for local and CDP tests.

use clap::{Parser, Subcommand};
use impromptu_mobile::{
    derive_ed25519_public_key_hex, seed_demo_store, sign_ui_bundle_manifest,
    verify_seeded_demo_store, verify_ui_bundle_dir, EmbeddedDemoConfig, EmbeddedDemoServer,
    UiBundleManifest, UI_BUNDLE_MANIFEST_FILE,
};
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "imp-mobile-demo",
    about = "Impromptu mobile demo Store & UI bundle tool"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generates a deterministic compact Sudoku `demo.sqlite` from canonical Store schemas.
    Seed {
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        manifest_out: Option<PathBuf>,
        #[arg(long, default_value = "0.0.1")]
        app_version: String,
        #[arg(long)]
        ui_version: String,
    },
    /// Verifies SQLite integrity and canonical entity counts of a `demo.sqlite` file.
    VerifyStore {
        #[arg(long)]
        db: PathBuf,
    },
    /// Fail-closed verification of an on-disk `ui-bundle` directory (`ui-bundle-manifest.json`).
    VerifyBundle {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        app_version: Option<String>,
        #[arg(long)]
        public_key_hex: Option<String>,
    },
    /// Signs `ui-bundle-manifest.json` in place using the hex Ed25519 seed in `signing_key_env`.
    SignBundle {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value = "IMP_UI_BUNDLE_ED25519_PRIVATE_KEY")]
        signing_key_env: String,
        #[arg(long)]
        key_id: Option<String>,
        /// Optional pinned 64-hex Ed25519 public key; fails closed before persisting on mismatch.
        #[arg(long)]
        expected_public_key_hex: Option<String>,
    },
    /// Prints the 64-hex Ed25519 verifying public key derived from the seed in `signing_key_env`.
    PublicKey {
        #[arg(long, default_value = "IMP_UI_BUNDLE_ED25519_PRIVATE_KEY")]
        signing_key_env: String,
    },
    /// Runs the embedded loopback demo server until SIGINT/SIGTERM (prints session JSON on stdout).
    Serve {
        #[arg(long)]
        bundled_db: PathBuf,
        #[arg(long)]
        app_support_dir: PathBuf,
        #[arg(long)]
        ui_assets_root: Option<PathBuf>,
        #[arg(long, default_value = "0.0.1")]
        app_version: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Optional env var holding a custom loopback auth token (never passed in argv).
        #[arg(long)]
        auth_token_env: Option<String>,
        /// Optional path to write session JSON (`0600`) once ready (never prints token on stdout).
        #[arg(long)]
        session_out: Option<PathBuf>,
    },
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.cmd {
        Command::Seed {
            output,
            manifest_out,
            app_version,
            ui_version,
        } => {
            let manifest =
                seed_demo_store(&output, manifest_out.as_deref(), &app_version, &ui_version)?;
            let out = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
            println!("{out}");
            Ok(())
        }
        Command::VerifyStore { db } => {
            let counts = verify_seeded_demo_store(&db)?;
            let out = serde_json::to_string_pretty(&counts).map_err(|e| e.to_string())?;
            println!("{out}");
            Ok(())
        }
        Command::VerifyBundle {
            dir,
            app_version,
            public_key_hex,
        } => {
            let m = verify_ui_bundle_dir(&dir, app_version.as_deref(), public_key_hex.as_deref())?;
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "ui_version": m.ui_version,
                    "asset_manifest_hash": m.asset_manifest_hash,
                    "min_app_version": m.min_app_version,
                    "files": m.files.len(),
                    "plugins": m.plugins.len(),
                    "signed": m.signature.is_some(),
                })
            );
            Ok(())
        }
        Command::PublicKey { signing_key_env } => {
            let seed_hex = std::env::var(&signing_key_env)
                .map_err(|_| format!("missing Ed25519 signing seed env var '{signing_key_env}'"))?;
            let public_key_hex = derive_ed25519_public_key_hex(&seed_hex)?;
            println!("{public_key_hex}");
            Ok(())
        }
        Command::SignBundle {
            dir,
            signing_key_env,
            key_id,
            expected_public_key_hex,
        } => {
            let seed_hex = std::env::var(&signing_key_env)
                .map_err(|_| format!("missing Ed25519 signing seed env var '{signing_key_env}'"))?;
            let path = dir.join(UI_BUNDLE_MANIFEST_FILE);
            let raw =
                fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
            let mut m: UiBundleManifest =
                serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
            let public_key_hex = sign_ui_bundle_manifest(&mut m, &seed_hex, key_id)?;
            if let Some(expected) = expected_public_key_hex {
                let want = expected.trim().to_ascii_lowercase();
                if want != public_key_hex {
                    return Err(format!(
                        "Ed25519 signing key public key mismatch: derived {public_key_hex} != expected {want}"
                    ));
                }
            }
            let mut out = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
            out.push(b'\n');
            let mut tmp =
                tempfile::NamedTempFile::new_in(&dir).map_err(|e| format!("temp manifest: {e}"))?;
            tmp.write_all(&out)
                .map_err(|e| format!("write manifest: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                tmp.as_file()
                    .set_permissions(fs::Permissions::from_mode(0o644))
                    .map_err(|e| format!("chmod manifest: {e}"))?;
            }
            tmp.as_file()
                .sync_all()
                .map_err(|e| format!("fsync manifest: {e}"))?;
            tmp.persist(&path)
                .map_err(|e| format!("persist manifest: {e}"))?;
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "ui_version": m.ui_version,
                    "public_key_hex": public_key_hex,
                    "key_id": m.key_id,
                })
            );
            Ok(())
        }
        Command::Serve {
            bundled_db,
            app_support_dir,
            ui_assets_root,
            app_version,
            port,
            auth_token_env,
            session_out,
        } => {
            let auth_token = match auth_token_env {
                Some(name) => Some(
                    std::env::var(&name)
                        .map_err(|_| format!("missing auth token env var '{name}'"))?,
                ),
                None => None,
            };
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("tokio runtime: {e}"))?;
            rt.block_on(async move {
                let srv = EmbeddedDemoServer::start(EmbeddedDemoConfig {
                    bundled_db_path: bundled_db,
                    app_support_dir,
                    app_version,
                    ui_assets_root,
                    port,
                    auth_token,
                })
                .await?;
                let session = srv.session();
                if let Some(out_path) = session_out {
                    let bytes = serde_json::to_vec_pretty(&session).map_err(|e| e.to_string())?;
                    fs::write(&out_path, bytes)
                        .map_err(|e| format!("write {}: {e}", out_path.display()))?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt as _;
                        let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(0o600));
                    }
                }
                println!(
                    "{}",
                    serde_json::json!({
                        "ok": true,
                        "base_url": session.base_url,
                        "port": session.port,
                        "ui_version": session.ui_version,
                        "store_path": session.store_path,
                        "store_action": session.store_action,
                    })
                );
                let _ = tokio::signal::ctrl_c().await;
                srv.shutdown().await;
                Ok(())
            })
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
