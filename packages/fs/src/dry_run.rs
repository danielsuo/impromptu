//! Side-effect-free `would_refuse` tool policy and [`SafeFs`] pre-checks.

use crate::contract::{
    TOOL_EDIT_FILE, TOOL_FS_LIST_WATCHES, TOOL_FS_UNWATCH, TOOL_FS_WATCH, TOOL_GLOB, TOOL_GREP,
    TOOL_READ_FILE,
};
use crate::policy::SafeFs;
use crate::Fs;
use impromptu_core::agent::ToolCall;
use impromptu_core::tool::{DoorClass, ToolAuthState, ToolAuthorizer, ToolInvocation};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsDryRunRefusal {
    pub refused: bool,
    pub checks: Vec<String>,
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<DoorClass>,
}

impl FsDryRunRefusal {
    pub fn into_result(&self) -> Result<(), String> {
        if self.refused {
            Err(self.reasons.join("; "))
        } else {
            Ok(())
        }
    }

    pub fn merge_from(&mut self, other: FsDryRunRefusal) {
        self.refused |= other.refused;
        for c in other.checks {
            if !self.checks.contains(&c) {
                self.checks.push(c);
            }
        }
        self.reasons.extend(other.reasons);
    }
}

pub fn fs_tool_door(name: &str) -> DoorClass {
    match name {
        TOOL_READ_FILE | TOOL_GLOB | TOOL_GREP | TOOL_FS_LIST_WATCHES => DoorClass::Read,
        TOOL_EDIT_FILE | TOOL_FS_WATCH | TOOL_FS_UNWATCH => DoorClass::TwoWay,
        _ => DoorClass::TwoWay,
    }
}

/// Evaluates [`SafeFs`] path-jail, credential denylist, [`crate::SearchScopePolicy`], and argument
/// validity without reading or mutating files.
pub fn would_refuse_fs_tool(tools: &Fs, call: &ToolCall) -> FsDryRunRefusal {
    SafeFs::from_fs(tools).would_refuse(call)
}

/// Dry-runs [`ToolAuthorizer`] enforcement plus optional [`SafeFs`] and backend checks.
/// When `fs_tools` is `None`, zero `SafeFs` refusal is applied (matching `[plugins.safe_fs] = false`).
pub async fn would_refuse_fs_tool_call(
    call: &ToolCall,
    policy: Option<&dyn ToolAuthorizer>,
    app: Option<&ToolAuthState>,
    fs_tools: Option<&Fs>,
) -> FsDryRunRefusal {
    let mut refusal = FsDryRunRefusal {
        door: Some(fs_tool_door(&call.name)),
        ..Default::default()
    };

    if let Some(pol) = policy {
        refusal.checks.push("tool_policy".into());
        let default_state = ToolAuthState::default();
        let st = app.unwrap_or(&default_state);
        let inv = ToolInvocation {
            id: call.id.clone(),
            name: call.name.clone(),
            args: call.args.clone(),
        };
        if let Err(err) = pol.check_call_dry_run(st, &inv, fs_tool_door(&call.name)).await {
            refusal.refused = true;
            refusal.reasons.push(err);
        }
    }

    if let Some(ft) = fs_tools {
        refusal.merge_from(ft.would_refuse_async(call).await);
    }
    refusal
}

