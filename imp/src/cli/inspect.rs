//! `imp inspect`: live & manifest-based runtime inspector and `*scratch*` dry-run explorer.
//!
//! Exposes a single, side-effect-free view over the exact [`RuntimeInspection`] model shared with
//! the out-of-process UI Runtime Inspector: plugins, hooks (in firing order and event-matched),
//! active tools + JSON Schemas + door/policy gating, registered `MethodSpec`s, store tables,
//! layered config provenance (`defaults` -> `config` -> `role` -> `env` -> `cli`), read-only Store
//! event trace, and non-persisting dry-run `rpc`, `tool`, and `*scratch*` `commit` validation.

mod collect;
mod dry_run;
mod render;

pub use collect::{collect_cli_inspection, RESTART_REQUIRED_KEYS};

use super::{AgentCli, OutputFormat};
use clap::{Args, Subcommand};
use collect::build_cli_config_inspection;
use dry_run::{
    run_commit_dry_run, run_rpc_dry_run, run_tool_dry_run, run_trace, CommitDryRunOpts,
    RpcDryRunOpts, TraceQueryOpts,
};
use render::{
    render_config, render_hooks, render_methods, render_overview, render_plugins, render_stack,
    render_tables, render_tools,
};
use std::path::{Path, PathBuf};

#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct InspectArgs {
    /// Emit machine-readable JSON on stdout.
    #[arg(long, global = true)]
    pub json: bool,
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

pub async fn run_inspect_command(
    cli: &AgentCli,
    args: &InspectArgs,
    cfg: Option<&Path>,
    builtin_plugin_roots: &[PathBuf],
) -> Result<(), String> {
    let as_json = args.json || cli.opts.output_format == OutputFormat::Json;

    if let Some(InspectCommand::Config { ref key }) = args.command {
        let cfg_insp = build_cli_config_inspection(cli, cfg)?;
        return render_config(&cfg_insp, key.as_deref(), as_json);
    }

    if let Some(InspectCommand::Stack) = args.command {
        let env_sel = std::env::var(impromptu_core::stack::STACK_ENV_VAR).ok();
        let resolved_cfg = impromptu_core::config::resolve_config_path(cfg);
        if cli.opts.stack.is_none() && env_sel.as_deref().is_none_or(|s| s.trim().is_empty()) {
            let has_stack = resolved_cfg
                .as_deref()
                .filter(|p| p.is_file())
                .and_then(|p| {
                    impromptu_core::config::load_config_json(p)
                        .ok()
                        .and_then(|v| {
                            impromptu_core::stack::parse_stack_entries(&v, p.parent()).ok()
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
        let entries = impromptu_core::stack::resolve_bootstrap_stack(
            cli.opts.stack.as_deref(),
            env_sel.as_deref(),
            resolved_cfg.as_deref(),
            &[],
        )?;
        let resolved = impromptu_core::stack::resolve_stack(&entries, &[])?;
        return render_stack(&resolved, as_json);
    }

    let (inspection, services) =
        collect_cli_inspection(cli, cfg, builtin_plugin_roots, args.live).await?;

    match &args.command {
        None => render_overview(&inspection, as_json),
        Some(InspectCommand::Stack) => unreachable!("handled above"),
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
