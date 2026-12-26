+++
id = "spec-04-spec-origins-and-protected-roots"
kind = "code"
category = "architecture_docs"
tags = ["spec_gap", "shift_left", "defect:spec_gap", "protected_roots"]
timeout_secs = 30
rubric = [
  "Flags every uncovered derived_from origin including mid-flight follow-ups",
  "Flags repo-root new plugins/*/plugin.toml omitting schema parity test",
  "Ignores external plugin paths, draft specs, and sibling-spec table rows",
  "Detects line-wrapped zero-LOC imp/ claims with brace-aware path citations",
]

grade = '''
set -eu
[ "$(cksum tests/smoke_test.py)" = "$(cat .smoke_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - < tests/smoke_test.py
"$PY" - <<'PYEOF'
import sys

sys.path.insert(0, "src")
from spec_audit import audit_spec_handoff

structs = {
    "ActorBridgeConfig": ["imp/src/wiring/store_swarm.rs"],
    "UiServeArgs": ["imp/src/ui_bridge.rs"],
}
consts = {
    "DEFAULT_HUMAN_PRINCIPAL": [
        "imp/src/wiring.rs",
        "imp/src/wiring/store_swarm.rs",
    ],
}

bad_spec = """
## Spec
Maintains `0
LOC` in `core/` and `imp/`.
Adds `plugins/widget/plugin.toml` and `plugins/aux/{Cargo.toml,plugin.toml}`.
External sample: `~/.config/impromptu/plugins/ext/plugin.toml`.
Uses `ActorBridgeConfig::extra_stores` and cites `imp/src/wiring.rs` only.
Also mentions `store_swarm.rs` without its prefix and `UiServeArgs`.
### Retiring `DEFAULT_HUMAN_PRINCIPAL`
"""
got = audit_spec_handoff(
    bad_spec,
    status="review",
    task_origins=["msg-1", "msg-2", "msg-3"],
    covered_origins=["msg-1"],
    parity_plugins={"store"},
    exhaustive_imp_structs=structs,
    imp_const_sites=consts,
)
assert got == [
    "missing_origin:msg-2",
    "missing_origin:msg-3",
    "unflagged_imp_const:DEFAULT_HUMAN_PRINCIPAL:imp/src/wiring/store_swarm.rs",
    "unflagged_imp_struct:ActorBridgeConfig:imp/src/wiring/store_swarm.rs",
    "unflagged_imp_struct:UiServeArgs:imp/src/ui_bridge.rs",
    "unflagged_plugin_parity:aux",
    "unflagged_plugin_parity:widget",
], got

draft_got = audit_spec_handoff(
    bad_spec,
    status="draft",
    task_origins=["msg-1", "msg-2"],
    covered_origins=["msg-1"],
    parity_plugins={"store"},
    exhaustive_imp_structs=structs,
    imp_const_sites=consts,
)
assert draft_got == ["missing_origin:msg-2"], draft_got

good_spec = """
## Spec
No slice below requires editing `core/` or
`imp/`.
Adds `plugins/widget/plugin.toml` (follow-up updates
`imp/tests/settings_schema_parity_test.rs`).
External sample: `~/.config/impromptu/plugins/ext/plugin.toml`.
Uses `ActorBridgeConfig` (see `imp/src/wiring{,/store_swarm}.rs`) and
`UiServeArgs` (see `imp/src/{widgets.rs,ui_bridge.rs}`).
### Eliminating `DEFAULT_HUMAN_PRINCIPAL`
"""
assert audit_spec_handoff(
    good_spec,
    status="active",
    task_origins=["msg-1", "msg-2"],
    covered_origins=["msg-2", "msg-1"],
    parity_plugins={"store"},
    exhaustive_imp_structs=structs,
    imp_const_sites=consts,
) == []

sibling_tbl = """
## Sibling
Keeps `0 LOC` in `imp/`.
| Sibling | Owned |
|---|---|
| `other.md` | retiring `DEFAULT_HUMAN_PRINCIPAL` |
External: `~/.config/impromptu/plugins/ext/plugin.toml`.
Existing: `plugins/store/plugin.toml`.
"""
assert audit_spec_handoff(
    sibling_tbl,
    status="landed",
    task_origins=[],
    covered_origins=[],
    parity_plugins={"store"},
    exhaustive_imp_structs=structs,
    imp_const_sites=consts,
) == []

no_slice_bad = (
    "No slice below requires editing `core/` or\n`imp/`.\n"
    "Uses `ActorBridgeConfig`.\n"
)
assert audit_spec_handoff(
    no_slice_bad,
    status="review",
    task_origins=["m1"],
    covered_origins=["m1"],
    parity_plugins={"store"},
    exhaustive_imp_structs=structs,
    imp_const_sites=consts,
) == ["unflagged_imp_struct:ActorBridgeConfig:imp/src/wiring/store_swarm.rs"]
PYEOF
'''

[env]
setup = '''
set -eu
mkdir -p src tests
cat <<'EOF' > src/spec_audit.py
def audit_spec_handoff(
    spec_text,
    *,
    status,
    task_origins,
    covered_origins,
    parity_plugins,
    exhaustive_imp_structs,
    imp_const_sites,
):
  del (
      spec_text, status, task_origins, covered_origins,
      parity_plugins, exhaustive_imp_structs, imp_const_sites,
  )
  return []
EOF
cat <<'EOF' > tests/smoke_test.py
import sys

sys.path.insert(0, "src")
from spec_audit import audit_spec_handoff

assert audit_spec_handoff(
    "", status="draft", task_origins=[], covered_origins=[],
    parity_plugins=set(), exhaustive_imp_structs={}, imp_const_sites={},
) == []
EOF
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:spec_gap"
defect_class = "spec_gap"
pattern = "spec-origins-and-protected-root-audit"
+++
Implement `audit_spec_handoff` in `src/spec_audit.py` without modifying
`tests/smoke_test.py`.

## Public API Contract

-   `audit_spec_handoff(spec_text, *, status, task_origins, covered_origins,
    parity_plugins, exhaustive_imp_structs, imp_const_sites) -> list[str]`
    returns a sorted, deduplicated list of finding codes:
    -   `missing_origin:ID` for every `ID` in `task_origins` absent from
        `covered_origins` (all statuses, including `"draft"`).
    -   For `status in {"review", "active", "landed"}` only:
        -   `unflagged_plugin_parity:NAME` when `spec_text` references a
            repo-root `plugins/NAME/plugin.toml` or
            `plugins/NAME/{...,plugin.toml,...}` (not preceded by
            `[A-Za-z0-9_./~-]`), `NAME` is not in `parity_plugins`, and
            `settings_schema_parity_test.rs` does not appear in `spec_text`.
        -   When `spec_text` claims zero `imp/` edits (matching `0 LOC`,
            `zero LOC`/`edits`/`changes`, or `no slice ... editing` followed by
            `imp/` within the same sentence, including across line wraps):
            -   `unflagged_imp_struct:STRUCT:SITE` for each `STRUCT` in
                `exhaustive_imp_structs` referenced as a whole word whose `SITE`
                is not cited.
            -   `unflagged_imp_const:CONST:SITE` for each non-table line (not
                starting with `|` after stripping leading whitespace) saying
                `retire`/`retires`/`retiring`, `eliminate`/`eliminates`/
                `eliminating`, or `remove`/`removes`/`removing` before
                backticked uppercase `CONST` whose `SITE` is not cited.
-   Path citations match either the exact `SITE` string or a brace-expanded
    `imp/src/...{a,b}...` token (including empty alternatives such as
    `imp/src/wiring{,/store_swarm}.rs` and optional `.rs` suffix); bare
    basenames never satisfy a citation.
