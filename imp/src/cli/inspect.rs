//! `imp inspect`: live & manifest-based runtime inspector and `*scratch*` dry-run explorer.
//!
//! Exposes a single, side-effect-free view over the exact [`RuntimeInspection`] model shared with
//! the out-of-process UI Runtime Inspector: plugins, hooks (in firing order and event-matched),
//! active tools + JSON Schemas + door/policy gating, registered `MethodSpec`s, store tables,
//! layered config provenance (`defaults` -> `config` -> `role` -> `env` -> `cli`), read-only Store
//! event trace, and non-persisting dry-run `rpc`, `tool`, and `*scratch*` `commit` validation.

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod collect;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod dry_run;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod render;
mod tree;

pub use tree::{cli_tree, CLI_TREE_SCHEMA};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
pub use collect::{collect_cli_inspection, RESTART_REQUIRED_KEYS};

use super::{AgentCli, OutputFormat};
use clap::{Args, Subcommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
use collect::build_cli_config_inspection;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
use dry_run::{
    run_commit_dry_run, run_rpc_dry_run, run_tool_dry_run, run_trace, CommitDryRunOpts,
    RpcDryRunOpts, TraceQueryOpts,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
use render::{
    render_config, render_hooks, render_methods, render_overview, render_plugins, render_stack,
    render_tables, render_tools,
};
use std::path::{Path, PathBuf};

#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct InspectArgs {
    /// Spawn enabled out-of-process plugins in an isolated sandbox to query live `tools/list` and `rpc/methods`.
    #[arg(long, global = true)]
    pub live: bool,
    #[command(subcommand)]
    pub command: Option<InspectCommand>,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum InspectCommand {
    /// Inspect discovered and active plugins, capabilities, surfaces, and warnings.
    Plugins {
        /// Optional plugin name filter.
        name: Option<String>,
    },
    /// Inspect registered event hooks in priority execution order, optionally matched to an event kind.
    Hooks {
        /// Optional event kind (e.g. `turn.start`, `tool.after`) to trace exact firing order.
        event: Option<String>,
    },
    /// Inspect active kernel, host, and plugin tools with door classes, policy status, and JSON Schemas.
    Tools {
        /// Optional tool name filter (shows full parameter schema in text mode when set).
        name: Option<String>,
        /// Include full parameter JSON Schemas in text output.
        #[arg(long)]
        schema: bool,
    },
    /// Inspect registered JSON-RPC 2.0 `MethodSpec`s and their input/output/chunk schemas.
    Methods {
        /// Optional method name or prefix filter (shows full schemas in text mode when set).
        method: Option<String>,
        /// Include full input/output JSON Schemas in text output.
        #[arg(long)]
        schema: bool,
    },
    /// Inspect effective configuration and its layered provenance stack (defaults/config/role/env/cli).
    Config {
        /// Optional dotted key or prefix filter (e.g. `model`, `store`, `tool_policy`).
        key: Option<String>,
    },
    /// Inspect resolved `[[stack]]` layers, shadow provenance, `cmd_overridden`, and pinned policies.
    Stack,
    /// Inspect the cross-plugin `ContractGraph` (groups, Funcs, events, state keys, requires) and run the 6-check audit.
    Graph {
        /// Output format: `table`, `json`, `dot`, or `mermaid`.
        #[arg(long, default_value = "table")]
        format: String,
        /// Optional entity scope filter (`all`, `agent`, or `store`).
        #[arg(long, default_value = "all")]
        scope: String,
        /// Exit non-zero if any contract error or warning is detected.
        #[arg(long)]
        check: bool,
        /// Simulate one or more group toggles (`<group>=on|off` or `<scope>:<group>=on|off`) without mutating config.
        #[arg(long = "toggle")]
        toggles: Vec<String>,
    },
    /// Run static architecture health gates (`G1–G11`) against a monotonic ratchet baseline.
    Arch {
        /// Repository root to inspect (defaults to workspace root or current directory).
        #[arg(long)]
        root: Option<PathBuf>,
        /// Exit non-zero if any metric exceeds the baseline in `--ratchet`.
        #[arg(long)]
        check: bool,
        /// Include downstream stack plugins/crates when checking cross-layer symbols and groups.
        #[arg(long = "with-stack")]
        with_stack: bool,
        /// Path to monotonic ratchet TOML (defaults to `<root>/tools/verify/arch_ratchet.toml` if present).
        #[arg(long)]
        ratchet: Option<PathBuf>,
    },
    /// Audit runtime efficiency (KV-cache/tokens, landing time, provider/quota balance) from Store telemetry.
    #[cfg(feature = "pkg-flywheel")]
    Efficiency {
        /// Rolling lookback window in hours (default: 24).
        #[arg(long = "window-hours", default_value_t = crate::builtins::DEFAULT_EFFICIENCY_WINDOW_HOURS)]
        window_hours: u64,
        /// Minimum model call samples required before emitting call/cache/provider metrics or findings.
        #[arg(long = "min-samples", default_value_t = crate::builtins::DEFAULT_MIN_CALL_SAMPLES)]
        min_samples: usize,
        /// Minimum task/review samples required before emitting lifecycle metrics or findings.
        #[arg(long = "min-task-samples", default_value_t = crate::builtins::DEFAULT_MIN_TASK_SAMPLES)]
        min_task_samples: usize,
        /// Optional monotonic ratchet TOML path to enforce against the efficiency HealthReport.
        #[arg(long)]
        ratchet: Option<PathBuf>,
        /// Exit non-zero if status is `fail` or any `--ratchet` metric regresses.
        #[arg(long)]
        check: bool,
        /// Optional deterministic epoch-millisecond cutoff override (defaults to Store clock).
        #[arg(long = "now-ms")]
        now_ms: Option<i64>,
    },
    /// Validate (and optionally idempotently backfill) Store nodes and edges against strict
    /// first-party `GraphSchemaRegistry` schemas.
    GraphSchema {
        /// Run the idempotent typed node/edge backfill before strict schema validation.
        #[arg(long)]
        backfill: bool,
        /// Exit non-zero if any live node or edge fails strict `GraphSchemaRegistry` validation.
        #[arg(long)]
        check: bool,
    },
    /// List every `imp` command, option, and accepted value, including hidden ones.
    Cli,
    /// Inspect Store table ownership, schemas, readers, and writers across plugins.
    Tables {
        /// Optional table name filter.
        name: Option<String>,
    },
    /// Inspect recent Store coordination/turn events without mutating the store.
    Trace {
        /// Maximum number of events to return.
        #[arg(long, default_value_t = 40)]
        limit: usize,
        /// Only return events with `seq > since_seq`.
        #[arg(long, default_value_t = 0)]
        since_seq: u64,
        /// Optional event kind filter (supports wildcard patterns like `turn.*`).
        #[arg(long)]
        kind: Option<String>,
    },
    /// Dry-run a JSON-RPC 2.0 call against its `MethodSpec` schema without side effects.
    Rpc {
        /// JSON-RPC method name (e.g. `tools/call`, `store/read`, `plugin/hello`).
        method: String,
        /// Optional JSON params payload (defaults to `{}`).
        params: Option<String>,
        /// For `store/read`, evaluate the read against an isolated `*scratch*` fork without mutating the store.
        #[arg(long)]
        simulate_read: bool,
    },
    /// Dry-run a tool call against its JSON Schema, capability grant, and active `ToolPolicy`.
    Tool {
        /// Tool name (e.g. `emit_event`, `get_input`, `shell`, `read_file`).
        name: String,
        /// Optional JSON object of tool arguments (defaults to `{}`).
        args: Option<String>,
    },
    /// Simulate an uncommitted `*scratch*` Store commit against an ephemeral in-memory fork.
    Commit {
        /// JSON array of `CommitOp` operations.
        #[arg(long)]
        ops: Option<String>,
        /// JSON array of `Precondition` guards.
        #[arg(long)]
        preconditions: Option<String>,
        /// JSON array of follow-up `StoreRead` queries evaluated against the uncommitted snapshot.
        #[arg(long)]
        reads: Option<String>,
        /// Full JSON `ScratchCommitRequest` object (`{preconditions, ops, reads, tables}`).
        #[arg(long)]
        request: Option<String>,
        /// Start from an empty in-memory store instead of forking the configured store.
        #[arg(long)]
        empty: bool,
    },
}

#[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn")))]
pub async fn run_inspect_command(
    cli: &AgentCli,
    args: &InspectArgs,
    cfg: Option<&Path>,
    _builtin_plugin_roots: &[PathBuf],
) -> Result<(), String> {
    let as_json = cli.opts.output_format == OutputFormat::Json;
    if let Some(InspectCommand::Cli) = args.command {
        return tree::run_cli_tree(<AgentCli as clap::CommandFactory>::command(), as_json);
    }
    let paths = crate::pkg::PkgPaths::resolve(cfg);
    match &args.command {
        None | Some(InspectCommand::Plugins { .. }) => {
            let filter = match &args.command {
                Some(InspectCommand::Plugins { name }) => name.as_deref(),
                _ => None,
            };
            let rep = crate::pkg::list_packages(&paths).map_err(|e| e.to_string())?;
            let plugins: Vec<_> = rep
                .packages
                .into_iter()
                .filter(|p| filter.is_none_or(|f| p.name == f))
                .collect();
            let builtins: Vec<&str> = crate::builtins::OSS_BUILTIN_PLUGIN_NAMES
                .iter()
                .copied()
                .filter(|b| filter.is_none_or(|f| *b == f))
                .collect();
            if as_json {
                let payload = serde_json::json!({
                    "ok": true,
                    "minimal": true,
                    "config_path": paths.config_path,
                    "builtins": builtins,
                    "plugins": plugins,
                    "hooks": [],
                    "tools": [],
                    "methods": crate::builtins::oss_builtin_contract_methods(),
                    "tables": [],
                });
                super::style::print_json(&payload)?;
            } else {
                let t = super::style::Theme::stdout();
                println!(
                    "{}",
                    t.header(
                        &format!(
                            "Impromptu minimal inspect: {} builtin(s), {} package(s) (config: {})",
                            builtins.len(),
                            plugins.len(),
                            paths.config_path.display()
                        ),
                        None,
                    )
                );
            }
            Ok(())
        }
        Some(_) => Err(super::emit_missing_provider(
            "inspect",
            "contract:agent_runtime@1",
            "pkg-store, pkg-services, pkg-swarm, pkg-turn",
            if as_json { OutputFormat::Json } else { cli.opts.output_format },
        )),
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
pub async fn run_inspect_command(
    cli: &AgentCli,
    args: &InspectArgs,
    cfg: Option<&Path>,
    builtin_plugin_roots: &[PathBuf],
) -> Result<(), String> {
    let as_json = cli.opts.output_format == OutputFormat::Json;

    if let Some(InspectCommand::Cli) = args.command {
        return tree::run_cli_tree(<AgentCli as clap::CommandFactory>::command(), as_json);
    }

    if let Some(InspectCommand::Config { ref key }) = args.command {
        let cfg_insp = build_cli_config_inspection(cli, cfg)?;
        return render_config(&cfg_insp, key.as_deref(), as_json);
    }

    if let Some(InspectCommand::Stack) = args.command {
        let env_sel = std::env::var(crate::runtime::stack::STACK_ENV_VAR).ok();
        let resolved_cfg = crate::runtime::resolve_config_path(cfg);
        if cli.opts.stack.is_none() && env_sel.as_deref().is_none_or(|s| s.trim().is_empty()) {
            let has_stack = resolved_cfg
                .as_deref()
                .filter(|p| p.is_file())
                .and_then(|p| {
                    crate::runtime::load_config_json(p)
                        .ok()
                        .and_then(|v| {
                            crate::runtime::stack::parse_stack_entries(&v, p.parent()).ok()
                        })
                })
                .is_some_and(|e| !e.is_empty());
            if !has_stack {
                if as_json {
                    println!(
                        "{{\"entries\":[],\"plugins\":{{}},\"note\":\"no [[stack]] configured\"}}"
                    );
                } else {
                    println!(
                        "No [[stack]] configured (using legacy discovery / built-in roots)."
                    );
                }
                return Ok(());
            }
        }
        let entries = crate::runtime::stack::resolve_bootstrap_stack(
            cli.opts.stack.as_deref(),
            env_sel.as_deref(),
            resolved_cfg.as_deref(),
            &[],
        )?;
        let resolved = crate::runtime::stack::resolve_stack(&entries, &[])?;
        return render_stack(&resolved, as_json);
    }

    if let Some(InspectCommand::Arch { ref root, check, with_stack, ref ratchet }) = args.command {
        let resolved_root = match root {
            Some(r) => r.clone(),
            None => resolve_arch_workspace_root(),
        };
        let include_stack = with_stack || cli.opts.stack.as_deref().is_some_and(|s| !s.trim().is_empty());
        let report = impromptu_services::contracts::run_arch_check(
            &impromptu_services::contracts::ArchCheckOptions {
                root: resolved_root,
                check,
                stack: include_stack,
                ratchet: ratchet.clone(),
            },
        )?;
        if as_json {
            let rendered = super::style::format_json(&report)
                .map_err(|e| format!("failed to serialize arch HealthReport: {e}"))?;
            println!("{rendered}");
        } else {
            print!("{}", impromptu_services::contracts::render_arch_text(&report, cli.opts.verbose));
        }
        if check && report.has_regression() {
            return Err("architecture ratchet check failed: one or more metrics exceeded baseline".to_string());
        }
        return Ok(());
    }

    if let Some(InspectCommand::GraphSchema { backfill, check }) = args.command {
        return run_inspect_graph_schema(cli, cfg, as_json, backfill, check);
    }
    #[cfg(feature = "pkg-flywheel")]
    if let Some(InspectCommand::Efficiency {
        window_hours,
        min_samples,
        min_task_samples,
        ref ratchet,
        check,
        now_ms,
    }) = args.command
    {
        return run_inspect_efficiency(
            cli,
            cfg,
            as_json,
            crate::builtins::InspectEfficiencyArgs {
                window_hours,
                min_samples,
                min_task_samples,
                now_ms,
                ratchet: ratchet.as_deref(),
                check,
                as_json,
                verbose: cli.opts.verbose,
            },
        );
    }

    let spinner = super::style::Spinner::start_if(
        !as_json && args.live,
        "Probing live plugins and runtime state...",
    );
    let (inspection, services) =
        collect_cli_inspection(cli, cfg, builtin_plugin_roots, args.live).await?;
    spinner.finish_clear();

    match &args.command {
        None => render_overview(&inspection, as_json),
        #[cfg(feature = "pkg-flywheel")]
        Some(InspectCommand::Efficiency { .. }) => unreachable!("handled above"),
        Some(
            InspectCommand::Cli
            | InspectCommand::Stack
            | InspectCommand::Arch { .. }
            | InspectCommand::GraphSchema { .. },
        ) => {
            unreachable!("handled above")
        }
        Some(InspectCommand::Plugins { name }) => {
            render_plugins(&inspection.plugins, name.as_deref(), as_json)
        }
        Some(InspectCommand::Hooks { event }) => {
            render_hooks(&inspection.hooks, event.as_deref(), as_json)
        }
        Some(InspectCommand::Tools { name, schema }) => {
            render_tools(&inspection.tools, name.as_deref(), *schema, as_json)
        }
        Some(InspectCommand::Methods { method, schema }) => {
            render_methods(&inspection.methods, method.as_deref(), *schema, as_json)
        }
        Some(InspectCommand::Config { key }) => {
            render_config(&inspection.config, key.as_deref(), as_json)
        }
        Some(InspectCommand::Graph { format, scope, check, toggles }) => {
            super::inspect_graph::run_inspect_graph(
                &services.oop_plugins.discovered,
                super::inspect_graph::InspectGraphOpts {
                    format,
                    scope,
                    check: *check,
                    toggles,
                    as_json,
                    cfg,
                },
            )
        }
        Some(InspectCommand::Tables { name }) => {
            render_tables(&inspection.tables, name.as_deref(), as_json)
        }
        Some(InspectCommand::Trace { limit, since_seq, kind }) => {
            run_trace(
                cli,
                cfg,
                &services,
                TraceQueryOpts {
                    limit: *limit,
                    since_seq: *since_seq,
                    kind: kind.as_deref(),
                    as_json,
                    builtin_plugin_roots,
                },
            )
            .await
        }
        Some(InspectCommand::Rpc { method, params, simulate_read }) => {
            run_rpc_dry_run(
                cli,
                cfg,
                &services,
                &inspection,
                RpcDryRunOpts {
                    method,
                    params: params.as_deref(),
                    simulate_read: *simulate_read,
                    as_json,
                },
            )
            .await
        }
        Some(InspectCommand::Tool { name, args: raw_args }) => {
            run_tool_dry_run(cli, cfg, &services, &inspection, name, raw_args.as_deref(), as_json)
                .await
        }
        Some(InspectCommand::Commit { ops, preconditions, reads, request, empty }) => {
            run_commit_dry_run(
                cli,
                cfg,
                &services,
                CommitDryRunOpts {
                    ops: ops.as_deref(),
                    preconditions: preconditions.as_deref(),
                    reads: reads.as_deref(),
                    request: request.as_deref(),
                    empty: *empty,
                    as_json,
                },
            )
        }
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-flywheel"))]
fn run_inspect_efficiency(
    cli: &AgentCli,
    cfg: Option<&Path>,
    _as_json: bool,
    args: crate::builtins::InspectEfficiencyArgs<'_>,
) -> Result<(), String> {
    let resolved_cfg = crate::runtime::resolve_config_path(cfg);
    let cfg_existing = resolved_cfg.as_deref().filter(|p| p.is_file());
    let store_cfg = impromptu_store::StoreConfig::load_from_path(cfg_existing)?;

    let explicit_store = cli.opts.store.as_deref();
    let candidate = match explicit_store {
        Some(p) => {
            if !p.is_file() {
                return Err(format!("store path '{}' does not exist", p.display()));
            }
            Some(p.to_path_buf())
        }
        None => {
            let p = store_cfg
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| crate::runtime::default_state_dir().join("store.db"));
            p.is_file().then_some(p)
        }
    };

    let store = match candidate {
        Some(path) => {
            let sock = std::env::var(impromptu_store::STORE_SOCKET_ENV)
                .ok()
                .and_then(|s| impromptu_core::pkg::runtime::opt_trimmed(Some(&s)))
                .map(PathBuf::from);
            let opener =
                impromptu_store::RpcStoreOpener::from_core_config(store_cfg.to_core_config())
                    .with_config_path(cfg_existing)
                    .with_optional_store_socket(sock.as_deref());
            use impromptu_store::StoreOpener;
            opener.open(&impromptu_store::StoreTarget::Sqlite(path))?
        }
        None => impromptu_store::in_memory_store(),
    };

    crate::builtins::run_inspect_efficiency_report(&store, args)
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
fn run_inspect_graph_schema(
    cli: &AgentCli,
    cfg: Option<&Path>,
    as_json: bool,
    backfill: bool,
    check: bool,
) -> Result<(), String> {
    let resolved_cfg = crate::runtime::resolve_config_path(cfg);
    let cfg_existing = resolved_cfg.as_deref().filter(|p| p.is_file());
    let store_cfg = impromptu_store::StoreConfig::load_from_path(cfg_existing)?;
    let path = match cli.opts.store.as_deref() {
        Some(p) => {
            if !p.is_file() {
                return Err(format!("store path '{}' does not exist", p.display()));
            }
            Some(p.to_path_buf())
        }
        None => {
            let p = store_cfg
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| crate::runtime::default_state_dir().join("store.db"));
            p.is_file().then_some(p)
        }
    };
    let store = match path {
        Some(p) => {
            let sock = std::env::var(impromptu_store::STORE_SOCKET_ENV)
                .ok()
                .and_then(|s| impromptu_core::pkg::runtime::opt_trimmed(Some(&s)))
                .map(PathBuf::from);
            let opener =
                impromptu_store::RpcStoreOpener::from_core_config(store_cfg.to_core_config())
                    .with_config_path(cfg_existing)
                    .with_optional_store_socket(sock.as_deref());
            use impromptu_store::StoreOpener;
            opener.open(&impromptu_store::StoreTarget::Sqlite(p))?
        }
        None => impromptu_store::in_memory_store(),
    };
    let mode = impromptu_store::resolve_store_schema_mode(cfg_existing)?;
    let registry = crate::builtins::builtin_strict_graph_schema_registry()?;
    let (backfill_report, validation) =
        crate::builtins::backfill_and_validate_builtin_store(&store, !backfill)?;
    if as_json {
        let out = serde_json::json!({
            "schema_mode": mode.as_str(),
            "registered_node_schemas": registry.node_schemas().len(),
            "registered_edge_schemas": registry.edge_schemas().len(),
            "backfill": backfill_report,
            "validation": validation,
        });
        super::style::print_json(&out)?;
    } else {
        let t = super::style::Theme::stdout();
        println!(
            "{}",
            t.header(
                &format!(
                    "Graph schema mode: {} ({} node schemas, {} edge schemas)",
                    mode.as_str(),
                    registry.node_schemas().len(),
                    registry.edge_schemas().len()
                ),
                None,
            )
        );
        if let Some(ref b) = backfill_report {
            println!(
                "Backfill: scanned {} nodes / {} edges; {} total mutations (dual_kind={}, feedback={}, float_ts={}, edges_migrated={}, edges_deduped={}, edges_skipped={})",
                b.nodes_scanned,
                b.edges.scanned,
                b.total_mutations(),
                b.dual_kind_nodes_repaired,
                b.standalone_feedback_tagged,
                b.float_timestamps_coerced,
                b.edges.migrated,
                b.edges.deduplicated,
                b.edges.unmatched,
            );
        }
        println!(
            "Validation: {} nodes scanned ({} errors), {} edges scanned ({} errors), clean={}",
            validation.nodes_scanned,
            validation.node_errors.len(),
            validation.edges_scanned,
            validation.edge_errors.len(),
            validation.is_clean(),
        );
        for v in validation.node_errors.iter().take(20) {
            println!("  node {}: {}", v.subject, v.message);
        }
        for v in validation.edge_errors.iter().take(20) {
            println!("  edge {}: {}", v.subject, v.message);
        }
    }
    if check && !validation.is_clean() {
        return Err(format!(
            "strict graph schema validation failed: {} node error(s), {} edge error(s)",
            validation.node_errors.len(),
            validation.edge_errors.len()
        ));
    }
    Ok(())
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
fn resolve_arch_workspace_root() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    for anc in cwd.ancestors() {
        if anc.join("Cargo.toml").is_file() && anc.join("packages").is_dir() {
            return anc.to_path_buf();
        }
    }
    cwd
}
