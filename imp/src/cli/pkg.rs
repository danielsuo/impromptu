//! CLI surface for `imp pkg {...}`, permanent top-level `imp install` / `imp uninstall`,
//! `imp init`, and `imp status` (`specs/packages.md` §5.1).

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
use super::setup::{run_setup_command, SetupCommand};
#[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
use super::DisabledCommandArgs;
use super::OutputFormat;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
use super::{PluginSetupCliArgs, RegistryCommand};
use crate::pkg::verify::default_ui_validator;
use crate::pkg::{
    archive::{write_sealed_archive, PackOpts},
    check_package_codegen_freshness, generate_package_types, init_package, install_package,
    list_packages, uninstall_package, validate_package_dir, verify_installed_package, InitOpts,
    InstallOpts, PkgPaths, ToggleOpts, UninstallOpts, ValidateOpts,
};
use clap::{Args, Subcommand};
use impromptu_core::pkg::{
    parse_package_manifest_str, PkgError, PkgErrorCode, TrustRing, PACKAGE_MANIFEST_FILE,
};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct PkgInstallArgs {
    /// Package `.tar.gz` archive or local package directory path.
    pub source: String,
    /// Skip interactive capability confirmation prompt (never bypasses Owner auth for policy overlays).
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Install local operator-authored directory as `Ring3a`.
    #[arg(long, conflicts_with = "link")]
    pub local: bool,
    /// Link a local directory in dev mode (`Ring3a`, watch-eligible).
    #[arg(long, conflicts_with = "local")]
    pub link: bool,
    /// Pin expected `package_sha256` (64 lowercase hex chars).
    #[arg(long = "sha256", value_name = "HEX")]
    pub sha256: Option<String>,
    /// Preferred provider package(s) to satisfy `[requires]` (repeatable).
    #[arg(long = "with", value_name = "PKG")]
    pub with_providers: Vec<String>,
    /// Install even if non-optional `[requires]` lack providers (marks package disabled).
    #[arg(long = "no-deps")]
    pub no_deps: bool,
    /// Enable only a comma-separated subset of slot addresses (e.g. `protocol,tool/bench`).
    #[arg(long, value_delimiter = ',')]
    pub slots: Vec<String>,
    /// Optional Store URL for Store seeding.
    #[arg(long = "store-url", value_name = "URL")]
    pub store_url: Option<String>,
    /// Allow replacing a compiled-in `Ring1a`/`Ring1b` builtin package (downgrades ring).
    #[arg(long = "replace-builtin")]
    pub replace_builtin: bool,
    /// Re-install even when the exact same `package_sha256` is already installed.
    #[arg(long)]
    pub force: bool,
    /// Print planned actions without writing disk or Store state.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Print machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct PkgUninstallArgs {
    /// Installed package name.
    pub name: String,
    /// Skip interactive confirmation prompt.
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Atomically uninstall/disable reverse-dependent packages as well.
    #[arg(long)]
    pub cascade: bool,
    /// Force uninstall even if other enabled packages depend on it.
    #[arg(long)]
    pub force: bool,
    /// Optional Store URL for Store recomposition.
    #[arg(long = "store-url", value_name = "URL")]
    pub store_url: Option<String>,
    /// Retain read-only deprecated schema record in `deprecated_schemas.json`.
    #[arg(long = "keep-policy-readonly")]
    pub keep_policy_readonly: bool,
    /// Exit cleanly (0) if the package is not installed.
    #[arg(long = "if-present")]
    pub if_present: bool,
    /// Print planned actions without modifying disk or Store state.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Print machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct ImpInitArgs {
    /// Default local loopback UI port recorded in a newly created config.toml.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    pub port: Option<u16>,
    /// Print planned actions without writing files or creating directories.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Print machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct PkgStatusArgs {
    /// Optional installed package name filter.
    pub target: Option<String>,
    /// Print machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum PkgCommand {
    /// Validate `package.toml`, slots, schemas, and `.d.ts` freshness.
    Validate {
        /// Installed package name or local package directory (defaults to `.`).
        target: Option<String>,
        /// Validate all installed packages in `~/.config/impromptu/packages/`.
        #[arg(long)]
        all: bool,
        /// Enforce `E_PKG_CODEGEN_STALE` freshness on `ui/types.gen.d.ts`.
        #[arg(long)]
        strict: bool,
        /// Target TrustRing for validation (`ring1a`, `ring2`, `ring3a`, `ring3b`).
        #[arg(long, default_value = "ring2")]
        ring: String,
        /// Spawn OOP slots to verify live `tools/list` parity.
        #[arg(long)]
        live: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Generate `ui/types.gen.d.ts` from schemas and tool specs.
    Codegen {
        /// Package directory (defaults to `.`).
        path: Option<PathBuf>,
        /// Fail with `E_PKG_CODEGEN_STALE` if `ui/types.gen.d.ts` differs or is missing.
        #[arg(long)]
        check: bool,
        /// Custom output `.d.ts` file path.
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Run codegen across all installed packages.
        #[arg(long)]
        all: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Validate strictly and write a sealed `.tar.gz` bundle.
    Pack {
        /// Package directory (defaults to `.`).
        path: Option<PathBuf>,
        /// Output `.tar.gz` path (defaults to `<name>-<version>.tar.gz`).
        #[arg(short = 'o', long = "out", value_name = "FILE")]
        out: Option<PathBuf>,
        /// Target triple (`x86_64-unknown-linux-gnu`, etc.) or `any`.
        #[arg(long, default_value = "any")]
        target: String,
        /// Include `tests/` and `verifiers/` in the sealed archive.
        #[arg(long = "include-tests")]
        include_tests: bool,
        /// Emit byte-reproducible ustar + gzip archives (`created_at_ms = 0`, normalized headers).
        #[arg(long)]
        reproducible: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Install or upgrade a package from `.tar.gz` or local directory.
    Install(PkgInstallArgs),
    /// Uninstall an installed package and clean `packages.lock.toml`.
    Uninstall(PkgUninstallArgs),
    /// List installed packages, builtins, slots, and providers.
    List {
        /// Show per-slot enable/disable breakdown.
        #[arg(long)]
        slots: bool,
        /// Show `[packages.providers]` bindings.
        #[arg(long)]
        providers: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Enable a package, slot (`pkg/ui`), or scoped group.
    Enable {
        /// Target package, `<pkg>/<slot>` address, or plugin/group name (when `--scope` is set).
        target: String,
        /// Toggle a plugin or `[[groups]]` group in `[plugins.*]` with contract preflight (`agent` or `store`).
        #[arg(long)]
        scope: Option<String>,
        /// Atomically enable connected dependencies.
        #[arg(long = "with-connected", visible_alias = "cascade")]
        with_connected: bool,
        /// Apply without prompting (or bypass contract preflight warnings when `--scope` is set).
        #[arg(short = 'y', long, visible_alias = "force")]
        yes: bool,
        /// Preview changes without writing `config.toml`.
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Disable a package, slot (`pkg/ui`), or scoped group.
    Disable {
        /// Target package, `<pkg>/<slot>` address, or plugin/group name (when `--scope` is set).
        target: String,
        /// Toggle a plugin or `[[groups]]` group in `[plugins.*]` with contract preflight (`agent` or `store`).
        #[arg(long)]
        scope: Option<String>,
        /// Atomically disable reverse dependents.
        #[arg(long = "with-connected", visible_alias = "cascade")]
        with_connected: bool,
        /// Apply without prompting (or bypass contract preflight warnings when `--scope` is set).
        #[arg(short = 'y', long)]
        yes: bool,
        /// Force disable even when required by another package (or bypass preflight warnings with `--scope`).
        #[arg(long)]
        force: bool,
        /// Preview changes without writing `config.toml`.
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Verify installed packages against `packages.lock.toml`.
    Verify {
        /// Installed package name (verifies all installed packages when omitted).
        name: Option<String>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Idempotently scaffold a validated package directory.
    Init {
        /// Package name (`^[a-z][a-z0-9_-]{0,63}$`).
        name: String,
        /// Comma-separated slots (`ui,protocol,tool,skill,state,agent`).
        #[arg(long, value_delimiter = ',')]
        slots: Vec<String>,
        /// Owned namespace slug (`^[a-z][a-z0-9_]{0,31}$`).
        #[arg(long)]
        namespace: Option<String>,
        /// UI tier when `ui` slot is selected (`view` or `frame`).
        #[arg(long = "ui-tier", default_value = "view")]
        ui_tier: String,
        /// Target output directory (defaults to `./<name>`).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Report `[setup]` readiness or installed package status.
    Status(PkgStatusArgs),
    /// Inspect or run `[setup]` steps (binaries, auth, secrets).
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    Setup(PluginSetupCliArgs),
    /// Inspect or complete declarative `[setup]` steps (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    Setup(DisabledCommandArgs),
    /// Run one plugin tool call against an ephemeral temporary Store.
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    Test {
        /// Configured plugin name or local plugin directory path.
        target: String,
        /// Tool name declared in plugin.toml.
        tool: String,
        /// JSON object arguments for the tool call.
        #[arg(default_value = "{}")]
        args: String,
    },
    /// Run one plugin tool call against an ephemeral temporary Store (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    Test(DisabledCommandArgs),
    /// Print JSON Schema for plugin manifests and wire messages.
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    Schema,
    /// Print the canonical JSON Schema for external plugin manifests (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    Schema(DisabledCommandArgs),
    /// Validate `plugin.toml` manifests and cross-plugin contracts.
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    Check {
        /// Configured plugin name or local plugin directory / plugin.toml path.
        target: Option<String>,
        /// Check all workspace (`plugins/`) and configured plugins (default when outside a single plugin dir).
        #[arg(long)]
        all: bool,
        /// Spawn runnable plugin binaries to verify live `tools/list` schema & door parity.
        #[arg(long)]
        live: bool,
        /// Treat contract warnings (dangling `on`, orphan `emits`, orphan/dangling/incomplete state keys) as errors.
        #[arg(long)]
        strict: bool,
        /// Optional entity scope filter (`all`, `agent`, or `store`).
        #[arg(long, default_value = "all")]
        scope: String,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Validate plugin.toml manifests and cross-plugin contracts (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    Check(DisabledCommandArgs),
    /// Sync `[[tools]]` metadata in `plugin.toml` from live plugins.
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    SyncManifest {
        /// Configured plugin name or local plugin directory / plugin.toml path.
        target: Option<String>,
        /// Sync all runnable workspace (`plugins/`) and configured plugins.
        #[arg(long)]
        all: bool,
    },
    /// Synchronize `[[tools]]` metadata in plugin.toml (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    SyncManifest(DisabledCommandArgs),
    /// Manage external plugin repositories in `registry.toml`.
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    Registry {
        #[command(subcommand)]
        command: RegistryCommand,
    },
    /// Manage external plugin repositories in `registry.toml` (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    Registry(DisabledCommandArgs),
    /// Check manifests and registry against `core::rpc` v1.
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    Compat {
        /// Configured plugin name or local plugin directory / plugin.toml path.
        target: Option<String>,
        /// Check all workspace (`plugins/`) and configured plugins.
        #[arg(long)]
        all: bool,
        /// Check entries listed in a `registry.toml` file (also auto-included by `--all` when present).
        #[arg(long, value_name = "PATH")]
        registry: Option<PathBuf>,
        /// Clone remote Git entries from `registry.toml` into an ephemeral temp dir during sweep.
        #[arg(long)]
        fetch: bool,
        /// Spawn runnable plugin binaries to verify live `tools/list` schema & door parity.
        #[arg(long)]
        live: bool,
        /// Explicit baseline protocol schema JSON path (defaults to `core/tests/rpc_schema_v1.json`).
        #[arg(long = "baseline-schema")]
        baseline_schema: Option<PathBuf>,
        /// Emit deterministic unified-diff auto-fix `.patch` files into this directory (dry-run).
        #[arg(long = "emit-patch")]
        emit_patch: Option<PathBuf>,
        /// Apply deterministic mechanical fixes directly to local `plugin.toml` files (TwoWay local edit only).
        #[arg(long)]
        apply: bool,
        /// Emit structured `.issue.json` and `.issue.md` payloads into this directory (never auto-files externally).
        #[arg(long = "emit-issues")]
        emit_issues: Option<PathBuf>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Sweep manifests and registry entries against `core::rpc` v1 (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    Compat(DisabledCommandArgs),
}

fn parse_ring_flag(raw: &str) -> Result<TrustRing, PkgError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ring1a" => Ok(TrustRing::Ring1a),
        "ring1b" => Ok(TrustRing::Ring1b),
        "ring2" => Ok(TrustRing::Ring2),
        "ring3a" => Ok(TrustRing::Ring3a),
        "ring3b" => Ok(TrustRing::Ring3b),
        other => Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "ring",
            format!("invalid --ring '{other}' (expected ring1a, ring1b, ring2, ring3a, ring3b)"),
        )),
    }
}

fn resolve_pkg_target_dir(paths: &PkgPaths, target: Option<&str>) -> PathBuf {
    match target {
        Some(t) => {
            let p = PathBuf::from(t);
            if p.exists() { p } else { paths.package_dir(t) }
        }
        None => PathBuf::from("."),
    }
}

#[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
fn missing_pkg_runtime(subcmd: &str, fmt: OutputFormat) -> Result<(), String> {
    Err(super::emit_missing_provider(
        subcmd,
        "contract:agent_runtime@1",
        "pkg-store, pkg-services, pkg-swarm, pkg-turn",
        fmt,
    ))
}

struct ScopedToggleArgs<'a> {
    target: &'a str,
    enabled: bool,
    scope: &'a str,
    with_connected: bool,
    yes: bool,
    dry_run: bool,
    as_json: bool,
}

fn run_scoped_group_toggle(
    args: ScopedToggleArgs<'_>,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    if args.target.contains('/') {
        return Err(format!(
            "--scope applies only to plugin/group names, not package slot address '{}'",
            args.target
        ));
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    {
        let _ = fmt;
        super::plugin_check::cmd_toggle_group(super::plugin_check::ToggleGroupOpts {
            name: args.target,
            enabled: args.enabled,
            scope: Some(args.scope),
            with_connected: args.with_connected,
            yes: args.yes,
            dry_run: args.dry_run,
            json_out: args.as_json,
            cfg,
        })
    }
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    {
        let _ = (args.scope, args.with_connected, args.yes, args.dry_run, args.as_json, cfg);
        let label = if args.enabled { "pkg enable --scope" } else { "pkg disable --scope" };
        missing_pkg_runtime(label, fmt)
    }
}

pub async fn run_pkg_command(
    cmd: &PkgCommand,
    cfg: Option<&Path>,
    fmt: OutputFormat,
    extra_rpc_methods: &[impromptu_core::rpc::MethodSpec],
) -> Result<(), String> {
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    let _ = extra_rpc_methods;
    let paths = PkgPaths::resolve(cfg);
    match cmd {
        PkgCommand::Validate { target, all, strict, ring, live: _, json } => {
            let parsed_ring = parse_ring_flag(ring).map_err(|e| e.to_string())?;
            let as_json = *json || fmt == OutputFormat::Json;
            let mut dirs = Vec::new();
            if *all {
                let rep = list_packages(&paths).map_err(|e| e.to_string())?;
                for p in rep.packages.into_iter().filter(|p| !p.builtin) {
                    dirs.push(paths.package_dir(&p.name));
                }
            } else {
                dirs.push(resolve_pkg_target_dir(&paths, target.as_deref()));
            }
            let mut reports = Vec::new();
            for dir in dirs {
                let opts = ValidateOpts {
                    ring: parsed_ring,
                    strict: *strict,
                    verify_sealed: false,
                    replace_builtin: false,
                    ..Default::default()
                };
                let val = validate_package_dir(&dir, &opts, default_ui_validator(), None)
                    .map_err(|e| e.to_string())?;
                reports.push(json!({
                    "name": val.manifest.name,
                    "version": val.manifest.version,
                    "namespace": val.manifest.namespace,
                    "ring": val.ring.as_str(),
                    "package_sha256": val.package_sha256,
                    "ok": true,
                }));
            }
            if as_json {
                super::style::print_json(&reports)?;
            } else {
                let t = super::style::Theme::stdout();
                let g = t.glyphs();
                for r in &reports {
                    let name = r["name"].as_str().unwrap_or("");
                    let ver = r["version"].as_str().unwrap_or("");
                    let ns = r["namespace"].as_str().unwrap_or("");
                    let ring = r["ring"].as_str().unwrap_or("");
                    let sha = r["package_sha256"].as_str().unwrap_or("");
                    if t.is_human() {
                        println!(
                            "{} {} {} {} {} {} {} {} {}",
                            t.ok(g.ok),
                            t.bold(name),
                            t.accent(&format!("v{ver}")),
                            t.dim(g.dot),
                            t.dim(&format!("ns={ns}")),
                            t.dim(g.dot),
                            t.dim(ring),
                            t.dim(g.dot),
                            t.dim(super::style::short_sha(sha)),
                        );
                    } else {
                        println!("OK {name} v{ver} (ns={ns}, ring={ring}, sha256={sha})");
                    }
                }
            }
            Ok(())
        }
        PkgCommand::Codegen { path, check, out, all, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            let dirs = if *all {
                let rep = list_packages(&paths).map_err(|e| e.to_string())?;
                rep.packages
                    .into_iter()
                    .filter(|p| !p.builtin)
                    .map(|p| paths.package_dir(&p.name))
                    .collect()
            } else {
                vec![path.clone().unwrap_or_else(|| PathBuf::from("."))]
            };
            let mut reports = Vec::new();
            for dir in dirs {
                let raw = fs::read_to_string(dir.join(PACKAGE_MANIFEST_FILE))
                    .map_err(|e| format!("failed reading {}: {e}", dir.join(PACKAGE_MANIFEST_FILE).display()))?;
                let pkg = parse_package_manifest_str(&raw).map_err(|e| e.to_string())?;
                let rep = generate_package_types(&dir, &pkg, out.as_deref(), *check)
                    .map_err(|e| e.to_string())?;
                reports.push(rep);
            }
            if as_json {
                super::style::print_json(&reports)?;
            } else {
                let t = super::style::Theme::stdout();
                for rep in &reports {
                    let action = if *check { "fresh" } else if rep.unchanged { "unchanged" } else { "wrote" };
                    let sha = if t.is_human() {
                        super::style::short_sha(&rep.source_sha256)
                    } else {
                        rep.source_sha256.as_str()
                    };
                    println!(
                        "{}",
                        t.ok_line(&format!(
                            "{} {} ({} schemas, {} tools, sha256={})",
                            t.bold(action),
                            t.accent(&rep.out_path.display().to_string()),
                            rep.schemas_processed,
                            rep.tools_processed,
                            t.dim(sha),
                        ))
                    );
                }
            }
            Ok(())
        }
        PkgCommand::Pack { path, out, target, include_tests, reproducible, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            let dir = path.clone().unwrap_or_else(|| PathBuf::from("."));
            let val_opts = ValidateOpts {
                ring: TrustRing::Ring2,
                strict: true,
                verify_sealed: false,
                host_target: Some(target.clone()),
                ..Default::default()
            };
            // Allow target="any" during pack validation.
            let mut check_opts = val_opts;
            if target == "any" {
                check_opts.host_target = None;
            }
            let spinner = super::style::Spinner::start_if(
                !as_json,
                format!("Validating and packing {}...", dir.display()),
            );
            let validated =
                validate_package_dir(&dir, &check_opts, default_ui_validator(), None)
                    .map_err(|e| e.to_string())?;
            check_package_codegen_freshness(&dir, &validated.manifest)
                .map_err(|e| e.to_string())?;
            let rep = write_sealed_archive(
                &dir,
                &validated.manifest,
                &PackOpts {
                    out_path: out.clone(),
                    target: Some(target.clone()),
                    include_tests: *include_tests,
                    reproducible: *reproducible,
                },
            )
            .map_err(|e| e.to_string())?;
            spinner.finish_clear();
            if as_json {
                super::style::print_json(&rep)?;
            } else {
                let t = super::style::Theme::stdout();
                let sha = if t.is_human() {
                    super::style::short_sha(&rep.package_sha256)
                } else {
                    rep.package_sha256.as_str()
                };
                println!(
                    "{}",
                    t.ok_line(&format!(
                        "Packed {} v{} -> {} ({} files, sha256={})",
                        t.bold(&rep.name),
                        rep.version,
                        t.accent(&rep.out_path.display().to_string()),
                        rep.file_count,
                        t.dim(sha),
                    ))
                );
            }
            Ok(())
        }
        PkgCommand::Install(args) => run_install_command(args, cfg, fmt).await,
        PkgCommand::Uninstall(args) => run_uninstall_command(args, cfg, fmt).await,
        PkgCommand::List { slots, providers, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            let rep = list_packages(&paths).map_err(|e| e.to_string())?;
            if as_json {
                super::style::print_json(&rep)?;
            } else {
                let t = super::style::Theme::stdout();
                let g = t.glyphs();
                let mut shown = 0usize;
                let builtin_count = rep.packages.iter().filter(|p| p.builtin).count();
                for p in &rep.packages {
                    if p.builtin && !*slots && !*providers {
                        continue;
                    }
                    shown += 1;
                    let state = if p.enabled { "enabled" } else { "disabled" };
                    if t.is_human() {
                        let mark = if p.enabled { t.ok(g.ok) } else { t.dim(g.dot) };
                        let st = if p.enabled { t.ok(state) } else { t.dim(state) };
                        println!(
                            "{mark} {} {} {} {} {} {st} {} {}",
                            t.bold(&format!("{:<18}", p.name)),
                            t.accent(&format!("v{}", p.version)),
                            t.dim(g.dot),
                            t.dim(p.ring.as_str()),
                            t.dim(g.dot),
                            t.dim(g.dot),
                            t.dim(&format!("ns={}", p.namespace)),
                        );
                    } else {
                        println!(
                            "{} v{} [{}] ({state}, ns={})",
                            p.name,
                            p.version,
                            p.ring.as_str(),
                            p.namespace
                        );
                    }
                    if *slots && !p.slots.is_empty() {
                        for (addr, en) in &p.slots {
                            let label = if *en { "enabled" } else { "disabled" };
                            if t.is_human() {
                                let styled = if *en { t.ok(label) } else { t.dim(label) };
                                println!("  {} {} {styled}", t.dim(g.step), t.dim(addr));
                            } else {
                                println!("  slot {addr}: {label}");
                            }
                        }
                    }
                }
                if shown == 0 && t.is_human() {
                    println!(
                        "{} {}",
                        t.dim(g.dot),
                        t.dim(&format!(
                            "No external packages ({builtin_count} built-in; try --slots or --providers)."
                        ))
                    );
                }
                if *providers && !rep.providers.is_empty() {
                    println!("{}", t.header("Providers:", None));
                    for (k, v) in &rep.providers {
                        println!("  {} = {}", t.accent(k), t.bold(v));
                    }
                }
            }
            Ok(())
        }
        PkgCommand::Enable { target, scope, with_connected, yes, dry_run, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            if let Some(scope) = scope.as_deref() {
                return run_scoped_group_toggle(
                    ScopedToggleArgs {
                        target,
                        enabled: true,
                        scope,
                        with_connected: *with_connected,
                        yes: *yes,
                        dry_run: *dry_run,
                        as_json,
                    },
                    cfg,
                    fmt,
                );
            }
            let rep = crate::pkg::enable_target(
                &paths,
                target,
                &ToggleOpts { cascade: *with_connected, force: false, dry_run: *dry_run },
            )
            .map_err(|e| e.to_string())?;
            if as_json {
                super::style::print_json(&rep)?;
            } else {
                let t = super::style::Theme::stdout();
                println!("{}", t.ok_line(&format!("Enabled {}", t.bold(&rep.affected.join(", ")))));
            }
            Ok(())
        }
        PkgCommand::Disable { target, scope, with_connected, yes, force, dry_run, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            if let Some(scope) = scope.as_deref() {
                run_scoped_group_toggle(
                    ScopedToggleArgs {
                        target,
                        enabled: false,
                        scope,
                        with_connected: *with_connected,
                        yes: *yes || *force,
                        dry_run: *dry_run,
                        as_json,
                    },
                    cfg,
                    fmt,
                )?;
                if !*dry_run {
                    crate::builtins::sweep_cos_on_configured_store_if_present(cfg).await?;
                }
                return Ok(());
            }
            let rep = crate::pkg::disable_target(
                &paths,
                target,
                &ToggleOpts { cascade: *with_connected, force: *force, dry_run: *dry_run },
            )
            .map_err(|e| e.to_string())?;
            if !rep.dry_run {
                crate::builtins::sweep_cos_on_configured_store_if_present(cfg).await?;
            }
            if as_json {
                super::style::print_json(&rep)?;
            } else {
                let t = super::style::Theme::stdout();
                println!("{}", t.ok_line(&format!("Disabled {}", t.bold(&rep.affected.join(", ")))));
            }
            Ok(())
        }
        PkgCommand::Verify { name, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            let names: Vec<String> = match name {
                Some(n) => vec![n.clone()],
                None => list_packages(&paths)
                    .map_err(|e| e.to_string())?
                    .packages
                    .into_iter()
                    .filter(|p| !p.builtin)
                    .map(|p| p.name)
                    .collect(),
            };
            let mut results = Vec::new();
            let spinner = super::style::Spinner::start_if(
                !as_json && !names.is_empty(),
                format!("Verifying {} package(s)...", names.len()),
            );
            for n in &names {
                let sha = verify_installed_package(&paths, n).map_err(|e| e.to_string())?;
                results.push(json!({ "name": n, "ok": true, "package_sha256": sha }));
            }
            spinner.finish_clear();
            if as_json {
                super::style::print_json(&results)?;
            } else {
                let t = super::style::Theme::stdout();
                for r in &results {
                    let name = r["name"].as_str().unwrap_or("");
                    let sha = r["package_sha256"].as_str().unwrap_or("");
                    let sha_disp = if t.is_human() { super::style::short_sha(sha) } else { sha };
                    println!(
                        "{}",
                        t.ok_line(&format!(
                            "VERIFIED {} (sha256={})",
                            t.bold(name),
                            t.dim(sha_disp)
                        ))
                    );
                }
            }
            Ok(())
        }
        PkgCommand::Init { name, slots, namespace, ui_tier, dir, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            let rep = init_package(&InitOpts {
                name: name.clone(),
                namespace: namespace.clone(),
                slots: slots.clone(),
                ui_tier: ui_tier.clone(),
                dir: dir.clone(),
            })
            .map_err(|e| e.to_string())?;
            if as_json {
                super::style::print_json(&rep)?;
            } else {
                let t = super::style::Theme::stdout();
                println!(
                    "{}",
                    t.ok_line(&format!(
                        "Initialized package '{}' in {}",
                        t.bold(&rep.name),
                        t.accent(&rep.root.display().to_string())
                    ))
                );
            }
            Ok(())
        }
        PkgCommand::Status(args) => run_pkg_status_command(args, &paths, cfg, fmt),
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
        PkgCommand::Setup(args) => super::secret::cmd_plugin_setup(args, cfg, fmt).await,
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
        PkgCommand::Setup(_) => missing_pkg_runtime("pkg setup", fmt),
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
        PkgCommand::Test { target, tool, args } => {
            super::plugin::cmd_test(target, tool, args, cfg).await
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
        PkgCommand::Test(_) => missing_pkg_runtime("pkg test", fmt),
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
        PkgCommand::Schema => super::plugin::cmd_schema(),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
        PkgCommand::Schema(_) => missing_pkg_runtime("pkg schema", fmt),
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
        PkgCommand::Check { target, all, live, strict, scope, json } => {
            super::plugin_check::cmd_check(super::plugin_check::CheckOpts {
                target: target.as_deref(),
                all: *all,
                live: *live,
                strict: *strict,
                scope: scope.as_str(),
                json_out: *json || fmt == OutputFormat::Json,
                cfg,
            })
            .await
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
        PkgCommand::Check(_) => missing_pkg_runtime("pkg check", fmt),
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
        PkgCommand::SyncManifest { target, all } => {
            super::plugin_check::cmd_sync_manifest(target.as_deref(), *all, cfg).await
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
        PkgCommand::SyncManifest(_) => missing_pkg_runtime("pkg sync-manifest", fmt),
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
        PkgCommand::Registry { command } => {
            super::plugin_registry::run_registry_command(command, cfg, fmt)
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
        PkgCommand::Registry(_) => missing_pkg_runtime("pkg registry", fmt),
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
        PkgCommand::Compat {
            target,
            all,
            registry,
            fetch,
            live,
            baseline_schema,
            emit_patch,
            apply,
            emit_issues,
            json,
        } => {
            let args = super::plugin_compat::CompatArgs {
                target: target.clone(),
                all: *all,
                registry: registry.clone(),
                fetch: *fetch,
                live: *live,
                baseline_schema: baseline_schema.clone(),
                emit_patch: emit_patch.clone(),
                apply: *apply,
                emit_issues: emit_issues.clone(),
                json_out: *json || fmt == OutputFormat::Json,
            };
            super::plugin_compat::cmd_compat(&args, cfg, extra_rpc_methods).await
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
        PkgCommand::Compat(_) => missing_pkg_runtime("pkg compat", fmt),
    }
}

fn run_pkg_status_command(
    args: &PkgStatusArgs,
    paths: &PkgPaths,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
    {
        if let Some(target) = args.target.as_deref() {
            let as_path = Path::new(target);
            let is_plugin_path = as_path.join("plugin.toml").is_file()
                || (as_path.is_file() && as_path.file_name().is_some_and(|n| n == "plugin.toml"));
            if !is_plugin_path {
                let lock = crate::pkg::read_lockfile(&paths.lockfile_path)
                    .map_err(|e| e.to_string())?;
                if lock.package.iter().any(|p| p.name == target) {
                    return run_status_command(args, cfg, fmt);
                }
            }
        }
        let as_json = args.json || fmt == OutputFormat::Json;
        super::secret::cmd_plugin_status(args.target.as_deref(), cfg, as_json)
    }
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
    {
        let _ = paths;
        run_status_command(args, cfg, fmt)
    }
}

pub async fn run_install_command(
    args: &PkgInstallArgs,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let paths = PkgPaths::resolve(cfg);
    let as_json = args.json || fmt == OutputFormat::Json;
    // Avoid animating while an interactive capability confirmation prompt may read stdin.
    let spinner = super::style::Spinner::start_if(
        !as_json && (args.yes || args.dry_run),
        format!("Installing {}...", args.source),
    );
    let rep = install_package(
        &paths,
        &InstallOpts {
            source: args.source.clone(),
            yes: args.yes,
            local: args.local,
            link: args.link,
            sha256_pin: args.sha256.clone(),
            with_providers: args.with_providers.clone(),
            no_deps: args.no_deps,
            slots_filter: args.slots.clone(),
            replace_builtin: args.replace_builtin,
            caller_is_owner: false,
            dry_run: args.dry_run,
            force: args.force,
        },
        default_ui_validator(),
        None,
    )
    .await
    .map_err(|e| e.to_string())?;
    spinner.finish_clear();
    if as_json {
        super::style::print_json(&rep)?;
    } else {
        let te = super::style::Theme::stderr();
        for w in &rep.warnings {
            eprintln!("{}", te.warn_line(w));
        }
        let verb = if rep.already_installed {
            "Already installed"
        } else if rep.upgraded {
            "Upgraded"
        } else {
            "Installed"
        };
        let t = super::style::Theme::stdout();
        let sha = if t.is_human() {
            super::style::short_sha(&rep.package_sha256)
        } else {
            rep.package_sha256.as_str()
        };
        println!(
            "{}",
            t.ok_line(&format!(
                "{verb} {} v{} [{}] -> {} (sha256={})",
                t.bold(&rep.name),
                rep.version,
                t.dim(rep.ring.as_str()),
                t.accent(&rep.installed_dir.display().to_string()),
                t.dim(sha),
            ))
        );
    }
    Ok(())
}

pub async fn run_uninstall_command(
    args: &PkgUninstallArgs,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let paths = PkgPaths::resolve(cfg);
    let as_json = args.json || fmt == OutputFormat::Json;
    let rep = uninstall_package(
        &paths,
        &UninstallOpts {
            name: args.name.clone(),
            yes: args.yes,
            cascade: args.cascade,
            force: args.force,
            keep_policy_readonly: args.keep_policy_readonly,
            if_present: args.if_present,
            caller_is_owner: false,
            dry_run: args.dry_run,
        },
        None,
    )
    .await
    .map_err(|e| e.to_string())?;
    if !args.dry_run && !rep.already_absent {
        crate::builtins::sweep_cos_on_configured_store_if_present(cfg).await?;
    }
    if as_json {
        super::style::print_json(&rep)?;
    } else if rep.already_absent {
        let t = super::style::Theme::stdout();
        println!("{}", t.dim(&format!("Package '{}' is not installed.", rep.name)));
    } else {
        let t = super::style::Theme::stdout();
        println!(
            "{}",
            t.ok_line(&format!("Uninstalled {}", t.bold(&rep.removed_packages.join(", "))))
        );
    }
    Ok(())
}

pub async fn run_imp_init_command(
    args: &ImpInitArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    fmt: OutputFormat,
    ui: Option<&dyn crate::UiBackend>,
) -> Result<(), String> {
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    {
        run_setup_command(
            &SetupCommand::Init { port: args.port, dry_run: args.dry_run, json: args.json },
            cfg,
            store,
            principal,
            fmt,
            ui,
        )
        .await
    }
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
    {
        let _ = (args, cfg, store, principal, ui);
        Err(super::emit_missing_provider(
            "init",
            "contract:store@1",
            "pkg-store, pkg-store-http",
            fmt,
        ))
    }
}

pub fn run_status_command(
    args: &PkgStatusArgs,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let paths = PkgPaths::resolve(cfg);
    let as_json = args.json || fmt == OutputFormat::Json;
    let rep = list_packages(&paths).map_err(|e| e.to_string())?;
    let installed: Vec<_> = rep
        .packages
        .into_iter()
        .filter(|p| !p.builtin && args.target.as_deref().is_none_or(|t| t == p.name))
        .collect();
    let payload = json!({
        "config_path": paths.config_path,
        "packages_dir": paths.packages_dir,
        "lockfile_path": paths.lockfile_path,
        "installed_count": installed.len(),
        "packages": installed,
        "providers": rep.providers,
    });
    if as_json {
        super::style::print_json(&payload)?;
    } else {
        let t = super::style::Theme::stdout();
        if t.is_human() {
            let g = t.glyphs();
            let path_max = t.columns.saturating_sub(30).max(20);
            let cfg_str = paths.config_path.display().to_string();
            let cfg_state = if paths.config_path.is_file() {
                format!("{} {}", t.ok(g.ok), t.ok("exists"))
            } else {
                format!("{} {}", t.dim(g.dot), t.dim("not created"))
            };
            let pkg_str = paths.packages_dir.display().to_string();
            let lock_str = paths.lockfile_path.display().to_string();
            let lock_state = if paths.lockfile_path.is_file() {
                format!("{} {}", t.ok(g.ok), t.ok("present"))
            } else {
                format!("{} {}", t.dim(g.dot), t.dim("none"))
            };
            let badge = t.dim(&format!("v{}", crate::build_version()));
            let rows = [
                ("Config", format!("{}  {cfg_state}", t.accent(&t.fit_path(&cfg_str, path_max)))),
                (
                    "Packages",
                    format!(
                        "{}  {}",
                        t.accent(&t.fit_path(&pkg_str, path_max)),
                        t.bold(&format!("{} installed", installed.len()))
                    ),
                ),
                ("Lockfile", format!("{}  {lock_state}", t.dim(&t.fit_path(&lock_str, path_max)))),
            ];
            println!("{}", t.card("imp status", Some(&badge), &rows));
            if installed.is_empty() {
                println!(
                    "  {} {}",
                    t.dim(g.dot),
                    t.dim("No external packages (try `imp install <path>` or `imp pkg list --slots`).")
                );
            } else {
                for p in &installed {
                    let mark = if p.enabled { t.ok(g.ok) } else { t.dim(g.dot) };
                    let st = if p.enabled { t.ok("enabled") } else { t.dim("disabled") };
                    println!(
                        "  {mark} {} {} {} {} {} {st}",
                        t.bold(&format!("{:<18}", p.name)),
                        t.accent(&format!("v{}", p.version)),
                        t.dim(g.dot),
                        t.dim(p.ring.as_str()),
                        t.dim(g.dot),
                    );
                }
            }
        } else {
            println!("Config:   {}", paths.config_path.display());
            println!("Packages: {} ({} installed)", paths.packages_dir.display(), installed.len());
            for p in &installed {
                println!(
                    "  {} v{} [{}] ({})",
                    p.name,
                    p.version,
                    p.ring.as_str(),
                    if p.enabled { "enabled" } else { "disabled" }
                );
            }
        }
    }
    Ok(())
}
