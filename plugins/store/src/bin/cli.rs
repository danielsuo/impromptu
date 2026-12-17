use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "store", about = "SQLite WAL graph store CLI")]
pub struct StoreCli {
    #[arg(long, global = true)]
    pub store: Option<PathBuf>,
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    #[arg(long, global = true)]
    pub principal: Option<String>,
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: StoreCommand,
}
#[derive(Debug, Subcommand)]
pub enum StoreCommand {
    Status {
        #[arg(long, default_value_t = 10)]
        events: usize,
    },
    Node {
        #[command(subcommand)]
        action: NodeCommand,
    },
    Edge {
        #[command(subcommand)]
        action: EdgeCommand,
    },
    Commit {
        #[arg(long)]
        preconditions: String,
        #[arg(long)]
        ops: String,
    },
    EventEmit {
        #[arg(long)]
        kind: String,
        #[arg(long)]
        target: String,
        #[arg(long, default_value = "{}")]
        payload: String,
    },
    #[command(visible_alias = "events-since")]
    Tail {
        #[arg(long, default_value_t = 0)]
        since: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long)]
        follow: bool,
    },
    Compact {
        #[arg(long)]
        event_kind: Option<String>,
        #[arg(long)]
        target_prefix: Option<String>,
        #[arg(long)]
        keep_latest_per_target: Option<usize>,
        #[arg(long = "prune-node")]
        prune_nodes: Vec<String>,
        #[arg(long)]
        purge_deleted_nodes: bool,
        #[arg(long)]
        purge_orphan_edges: bool,
        #[arg(long = "drop-empty-table")]
        drop_empty_tables: Vec<String>,
        #[arg(long)]
        no_vacuum: bool,
        #[arg(long)]
        dry_run: bool,
    },
}
#[derive(Debug, Subcommand)]
pub enum NodeCommand {
    Put {
        #[arg(long)]
        id: Option<String>,
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long)]
        body: String,
        #[arg(long)]
        expected_version: Option<u64>,
    },
    Get {
        #[arg(long)]
        id: String,
    },
    Query {
        #[arg(long)]
        owner: Option<String>,
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long = "any-tag", value_delimiter = ',')]
        any_tags: Vec<String>,
        #[arg(long = "exclude-tag", value_delimiter = ',')]
        exclude_tags: Vec<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    Tag {
        #[arg(long)]
        id: String,
        #[arg(long = "tag", value_delimiter = ',', required = true)]
        tags: Vec<String>,
        #[arg(long)]
        expected_version: Option<u64>,
    },
    Untag {
        #[arg(long)]
        id: String,
        #[arg(long = "tag", value_delimiter = ',', required = true)]
        tags: Vec<String>,
        #[arg(long)]
        expected_version: Option<u64>,
    },
    Delete {
        #[arg(long)]
        id: String,
        #[arg(long)]
        expected_version: Option<u64>,
    },
}
#[derive(Debug, Subcommand)]
pub enum EdgeCommand {
    Add {
        #[arg(long)]
        src: String,
        #[arg(long)]
        dst: String,
        #[arg(long)]
        kind: Option<String>,
    },
    Remove {
        #[arg(long)]
        src: String,
        #[arg(long)]
        dst: String,
        #[arg(long)]
        kind: Option<String>,
    },
    List {
        #[arg(long)]
        src: Option<String>,
        #[arg(long)]
        dst: Option<String>,
        #[arg(long)]
        kind: Option<String>,
    },
}
