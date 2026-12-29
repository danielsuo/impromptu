//! Side-effect-free `would_refuse` tool policy, workspace-jail, and sandbox pre-checks.

use crate::contract::TOOL_RUN_SHELL_COMMAND;
use crate::guard::collect_shell_path_candidates;
use crate::sandbox::SandboxConfig;
use crate::Shell;
use crate::path_guard::strip_home_prefix;
use crate::local_io::canonical_root_check;
use impromptu_core::pkg::runtime::fold_lexical_path;
use impromptu_core::agent::ToolCall;
use impromptu_core::tool::{DoorClass, ToolAuthState, ToolAuthorizer, ToolInvocation};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DryRunRefusal {
    pub refused: bool,
    pub checks: Vec<String>,
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<DoorClass>,
}

impl DryRunRefusal {
    pub fn into_result(&self) -> Result<(), String> {
        if self.refused {
            Err(self.reasons.join("; "))
        } else {
            Ok(())
        }
    }

    pub fn merge_from(&mut self, other: DryRunRefusal) {
        self.refused |= other.refused;
        for c in other.checks {
            if !self.checks.contains(&c) {
                self.checks.push(c);
            }
        }
        self.reasons.extend(other.reasons);
    }
}

fn is_benign_device_path(cand: &str) -> bool {
    matches!(
        cand,
        "/dev/null" | "/dev/zero" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr"
    )
}

fn looks_like_fs_path(cand: &str) -> bool {
    cand == ".."
        || cand == "."
        || cand.starts_with('/')
        || cand.starts_with("~/")
        || cand.starts_with('~')
        || cand == "$HOME"
        || cand == "${HOME}"
        || cand.starts_with("$HOME/")
        || cand.starts_with("${HOME}/")
        || cand.starts_with("./")
        || cand.starts_with("../")
        || cand.contains('/')
}

fn expand_candidate_path(cand: &str) -> Result<PathBuf, String> {
    if cand == "$HOME" || cand == "${HOME}" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| format!("workspace jail violation: unset HOME in '{cand}'"));
    }
    if let Some(rest) = cand
        .strip_prefix("$HOME/")
        .or_else(|| cand.strip_prefix("${HOME}/"))
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| format!("workspace jail violation: unset HOME in '{cand}'"))?;
        return Ok(home.join(rest));
    }
    if cand.starts_with('~') {
        let (_, expanded) = strip_home_prefix(cand);
        return expanded.ok_or_else(|| {
            format!("workspace jail violation: unexpanded user home path '{cand}'")
        });
    }
    Ok(PathBuf::from(cand))
}

pub(crate) fn check_workspace_jail(
    cmd: &str,
    root: &Path,
    spill_dir: Option<&Path>,
) -> Result<(), String> {
    if !root.is_dir() {
        return Err(format!(
            "workspace jail violation: workspace root '{}' is not an accessible directory",
            root.display()
        ));
    }
    let folded_root = fold_lexical_path(root);
    let folded_spill = spill_dir.map(fold_lexical_path);
    for cand in collect_shell_path_candidates(cmd) {
        if cand == "-" || cand == "--" || is_benign_device_path(&cand) || !looks_like_fs_path(&cand)
        {
            continue;
        }
        let base = expand_candidate_path(&cand)?;
        let joined = if base.is_absolute() {
            base
        } else {
            folded_root.join(base)
        };
        let resolved = fold_lexical_path(&joined);
        let in_spill = folded_spill
            .as_ref()
            .is_some_and(|sp| resolved.starts_with(sp));
        if !resolved.starts_with(&folded_root) && !in_spill {
            return Err(format!(
                "workspace jail violation: path '{cand}' resolves to '{}' outside workspace root '{}'",
                resolved.display(),
                folded_root.display()
            ));
        }
        if !in_spill {
            let mut probe = resolved.as_path();
            while !probe.exists() {
                match probe.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => probe = parent,
                    _ => break,
                }
            }
            if probe.exists() {
                canonical_root_check(probe, root)?;
            }
        }
    }
    Ok(())
}

fn push_path_parts(path: &Path, out: &mut Vec<OsString>) {
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
            Component::ParentDir => out.push(OsString::from("..")),
            Component::Normal(name) => out.push(name.to_os_string()),
        }
    }
}

/// Resolves an absolute path component-by-component from `/`, following each symlink (including
/// dangling symlinks, up to 16 hops) before popping `..` (clamped at `/`) so symlink-parent
/// traversals such as `link/../secret` match kernel path resolution.
fn resolve_path_following_symlinks(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!(
            "cannot resolve non-absolute path '{}'",
            path.display()
        ));
    }
    let mut initial = Vec::new();
    push_path_parts(path, &mut initial);
    let mut pending = VecDeque::from(initial);
    let mut cur = PathBuf::from("/");
    let mut hops = 0usize;
    let mut missing = false;

    while let Some(part) = pending.pop_front() {
        if part == ".." {
            // `PathBuf::pop` leaves "/" unchanged, clamping `..` at the filesystem root.
            cur.pop();
            missing = false;
            continue;
        }
        cur.push(&part);
        if missing {
            continue;
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                hops += 1;
                if hops > 16 {
                    return Err(format!(
                        "too many symlink hops while resolving '{}'",
                        path.display()
                    ));
                }
                let target = std::fs::read_link(&cur)
                    .map_err(|e| format!("cannot read symlink '{}': {e}", cur.display()))?;
                if target.is_absolute() {
                    cur = PathBuf::from("/");
                } else {
                    cur.pop();
                }
                let mut target_parts = Vec::new();
                push_path_parts(&target, &mut target_parts);
                for tp in target_parts.into_iter().rev() {
                    pending.push_front(tp);
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing = true;
            }
            Err(e) => {
                return Err(format!("cannot inspect path '{}': {e}", cur.display()));
            }
        }
    }
    Ok(cur)
}

/// Checks that every filesystem-like path candidate (or bare symlink in `base_cwd`) in `cmd`,
/// resolved relative to canonical `base_cwd`, stays inside at least one canonical directory in
/// `canon_roots` (or `spill_dir`).
pub(crate) fn check_command_paths_in_roots(
    cmd: &str,
    base_cwd: &Path,
    canon_roots: &[PathBuf],
    spill_dir: Option<&Path>,
) -> Result<(), String> {
    if canon_roots.is_empty() {
        return Err("path containment violation: no allowed roots remain".into());
    }
    let canon_spill = spill_dir
        .filter(|sp| sp.is_absolute())
        .and_then(|sp| resolve_path_following_symlinks(sp).ok());
    for cand in collect_shell_path_candidates(cmd) {
        if cand == "-" || cand == "--" || is_benign_device_path(&cand) {
            continue;
        }
        if !looks_like_fs_path(&cand)
            && !std::fs::symlink_metadata(base_cwd.join(&cand))
                .is_ok_and(|m| m.file_type().is_symlink())
        {
            continue;
        }
        let base = expand_candidate_path(&cand)?;
        let joined = if base.is_absolute() {
            base
        } else {
            base_cwd.join(base)
        };
        let canon_resolved = resolve_path_following_symlinks(&joined)?;
        if canon_spill
            .as_ref()
            .is_some_and(|sp| canon_resolved.starts_with(sp))
        {
            continue;
        }
        if !canon_roots.iter().any(|root| canon_resolved.starts_with(root)) {
            let roots_desc = canon_roots
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "path '{cand}' resolves to '{}' outside allowed roots [{roots_desc}]",
                canon_resolved.display()
            ));
        }
    }
    Ok(())
}

/// Evaluates all `packages/shell/` safety guards, optional lexical workspace-jail containment, and
/// strict sandbox readiness without mutating the filesystem or spawning the target command.
pub fn would_refuse_shell_command(
    command: &str,
    root: Option<&Path>,
    protected_pids: &[u32],
    spill_dir: Option<&Path>,
    enforce_workspace_jail: bool,
    sandbox: &SandboxConfig,
) -> DryRunRefusal {
    crate::policy::SafeShell {
        root_dir: root.map(Path::to_path_buf),
        protected_pids: protected_pids.to_vec(),
        spill_dir: spill_dir.map(Path::to_path_buf),
        workspace_jail: enforce_workspace_jail,
        kill_guard: true,
        deny_credentials: true,
        allow_prefixes: Vec::new(),
        deny_prefixes: Vec::new(),
        sandbox: sandbox.clone(),
    }
    .would_refuse(command)
}

/// Dry-runs [`ToolAuthorizer`] enforcement (taint, allow/deny lists, max_door, resource scopes, and
/// `require_one_way_confirmation`) plus [`would_refuse_shell_command`] for `run_shell_command`
/// without mutating state, prompting interactively, or spawning any shell subprocess.
pub async fn would_refuse_tool_call(
    call: &ToolCall,
    door: DoorClass,
    policy: Option<&dyn ToolAuthorizer>,
    app: Option<&ToolAuthState>,
    shell_tools: Option<&Shell>,
) -> DryRunRefusal {
    let mut checks = Vec::new();
    let mut reasons = Vec::new();

    if let Some(pol) = policy {
        checks.push("tool_policy".into());
        let default_state = ToolAuthState::default();
        let st = app.unwrap_or(&default_state);
        let inv = ToolInvocation {
            id: call.id.clone(),
            name: call.name.clone(),
            args: call.args.clone(),
        };
        if let Err(err) = pol.check_call_dry_run(st, &inv, door).await {
            reasons.push(err);
        }
    }

    if call.name == TOOL_RUN_SHELL_COMMAND {
        if let Some(st) = shell_tools {
            match call.args.get("command").and_then(Value::as_str) {
                Some(cmd) => {
                    let sh = st.would_refuse_async(cmd).await;
                    for c in sh.checks {
                        if !checks.contains(&c) {
                            checks.push(c);
                        }
                    }
                    reasons.extend(sh.reasons);
                }
                None => {
                    checks.push("tool_schema".into());
                    reasons.push("run_shell_command requires string `command` argument".into());
                }
            }
        }
    }

    DryRunRefusal {
        refused: !reasons.is_empty(),
        checks,
        reasons,
        door: Some(door),
    }
}
