//! `imp inspect cli`: the real `imp` command tree, read from `clap` rather than from help text.
//!
//! `tools/verify/map.sh --cli` runs every entry listed here, so a new command, option, or value is
//! picked up as soon as it compiles.

use clap::{Arg, ArgAction, Command};
use serde_json::{json, Value};

/// Schema identifier of the `imp inspect cli --json` payload.
pub const CLI_TREE_SCHEMA: &str = "imp.inspect.cli@v1";

/// Walks `root` depth-first and returns every command with the arguments it declares itself.
///
/// Options inherited from a parent command (`global = true`) are listed once, on the command that
/// declares them. Clap's generated `help` commands are left out.
pub fn cli_tree(mut root: Command) -> Value {
    root.build();
    let mut commands = Vec::new();
    walk(&root, None, root.get_name().to_string(), false, &mut commands);
    json!({
        "schema": CLI_TREE_SCHEMA,
        "version": root.get_version().unwrap_or_default(),
        "commands": commands,
    })
}

fn walk(cmd: &Command, parent: Option<&Command>, path: String, hidden: bool, out: &mut Vec<Value>) {
    let hidden = hidden || cmd.is_hide_set();
    let args: Vec<Value> = cmd
        .get_arguments()
        .filter(|a| !matches!(a.get_action(), ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong | ArgAction::Version))
        .filter(|a| !parent.is_some_and(|p| is_inherited(p, a)))
        .map(arg_json)
        .collect();
    let subs: Vec<&Command> = cmd.get_subcommands().filter(|s| s.get_name() != "help").collect();
    out.push(json!({
        "path": path,
        "about": cmd.get_about().map(ToString::to_string).unwrap_or_default(),
        "aliases": cmd.get_all_aliases().collect::<Vec<_>>(),
        "hidden": hidden,
        "needs_subcommand": cmd.is_subcommand_required_set(),
        "args": args,
    }));
    for sub in subs {
        walk(sub, Some(cmd), format!("{path} {}", sub.get_name()), hidden, out);
    }
}

fn help_text(arg: &Arg) -> String {
    arg.get_help().map(ToString::to_string).unwrap_or_default()
}

fn is_inherited(parent: &Command, arg: &Arg) -> bool {
    arg.is_global_set()
        && parent.get_arguments().any(|p| {
            p.is_global_set()
                && p.get_id() == arg.get_id()
                && p.get_long() == arg.get_long()
                && help_text(p) == help_text(arg)
        })
}

fn arg_json(arg: &Arg) -> Value {
    let takes_value = arg.get_action().takes_values();
    let values: Vec<String> = if takes_value {
        arg.get_possible_values().iter().map(|v| v.get_name().to_string()).collect()
    } else {
        Vec::new()
    };
    let num = arg.get_num_args();
    json!({
        "id": arg.get_id().as_str(),
        "long": arg.get_long(),
        "short": arg.get_short().map(String::from),
        "aliases": arg.get_all_aliases().unwrap_or_default(),
        "positional": arg.is_positional(),
        "required": arg.is_required_set(),
        "global": arg.is_global_set(),
        "hidden": arg.is_hide_set(),
        "takes_value": takes_value,
        "value_optional": takes_value && num.is_some_and(|n| n.min_values() == 0),
        "require_equals": arg.is_require_equals_set(),
        "multiple": matches!(arg.get_action(), ArgAction::Append),
        "last": arg.is_last_set(),
        "values": values,
        "help": help_text(arg),
    })
}

/// Prints the tree as JSON, or as one indented line per command in text mode.
pub fn run_cli_tree(root: Command, as_json: bool) -> Result<(), String> {
    let tree = cli_tree(root);
    if as_json {
        return crate::cli::style::print_json(&tree);
    }
    for cmd in tree["commands"].as_array().into_iter().flatten() {
        let path = cmd["path"].as_str().unwrap_or_default();
        let depth = path.split(' ').count().saturating_sub(1);
        let hidden = if cmd["hidden"] == true { " (hidden)" } else { "" };
        let args = cmd["args"].as_array().map_or(0, Vec::len);
        println!("{}{path}{hidden}: {args} argument(s)", "  ".repeat(depth));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::cli_tree;
    use crate::cli::AgentCli;
    use clap::CommandFactory;
    use serde_json::Value;

    fn find<'a>(tree: &'a Value, path: &str) -> &'a Value {
        let commands = tree["commands"].as_array().unwrap();
        commands.iter().find(|c| c["path"] == path).unwrap_or_else(|| panic!("missing {path}"))
    }

    fn arg<'a>(cmd: &'a Value, id: &str) -> Option<&'a Value> {
        cmd["args"].as_array().unwrap().iter().find(|a| a["id"] == id)
    }

    fn count(cmd: &clap::Command) -> usize {
        1 + cmd.get_subcommands().filter(|s| s.get_name() != "help").map(count).sum::<usize>()
    }

    #[test]
    fn lists_every_command_including_hidden_ones() {
        let tree = cli_tree(AgentCli::command());
        assert_eq!(tree["commands"].as_array().unwrap().len(), count(&AgentCli::command()));
        assert_eq!(find(&tree, "imp status")["hidden"], false);
        assert_eq!(find(&tree, "imp run")["hidden"], true);
        // A visible child of a hidden command cannot be found from help, so it is hidden too.
        assert_eq!(find(&tree, "imp inspect config")["hidden"], true);
        assert!(tree["commands"].as_array().unwrap().iter().all(|c| !c["path"].as_str().unwrap().ends_with(" help")));
    }

    #[test]
    fn lists_inherited_options_once_and_keeps_value_rules() {
        let tree = cli_tree(AgentCli::command());
        assert_eq!(arg(find(&tree, "imp"), "config").unwrap()["global"], true);
        assert!(arg(find(&tree, "imp status"), "config").is_none());

        let map = find(&tree, "imp map");
        let affected = arg(map, "affected").unwrap();
        assert_eq!(affected["takes_value"], true);
        assert_eq!(affected["value_optional"], true);
        assert_eq!(arg(map, "scheme").unwrap()["values"], serde_json::json!(["dark", "light"]));
        assert_eq!(arg(map, "live").unwrap()["values"], serde_json::json!([]));
        assert_eq!(arg(map, "extra").unwrap()["last"], true);
        assert!(arg(find(&tree, "imp map extract"), "scheme").is_none());
    }
}
