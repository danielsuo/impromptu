//! Pure-Rust v2 package scaffolder (`imp pkg init`, `specs/packages.md` §§5.1, 5.6).

use super::codegen::generate_package_types;
use super::verify::{default_ui_validator, validate_package_dir, ValidateOpts};
use impromptu_core::pkg::{parse_package_manifest_str, PkgError, PkgErrorCode, TrustRing};
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct InitOpts {
    pub name: String,
    pub namespace: Option<String>,
    pub slots: Vec<String>,
    pub ui_tier: String,
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitReport {
    pub name: String,
    pub namespace: String,
    pub root: PathBuf,
    pub slots: Vec<String>,
    pub files_created: Vec<String>,
}

pub fn init_package(opts: &InitOpts) -> Result<InitReport, PkgError> {
    let name = opts.name.trim();
    let ns = opts
        .namespace
        .clone()
        .unwrap_or_else(|| name.replace('-', "_"));
    let root = opts.dir.clone().unwrap_or_else(|| PathBuf::from(name));
    if root.join("package.toml").exists() {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            root.join("package.toml").display().to_string(),
            "package.toml already exists in target directory",
        ));
    }

    let mut chosen: BTreeSet<String> = if opts.slots.is_empty() {
        ["protocol", "skill"].iter().map(|s| (*s).to_string()).collect()
    } else {
        opts.slots
            .iter()
            .flat_map(|s| s.split(','))
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    };
    if chosen.is_empty() {
        chosen.insert("skill".to_string());
    }
    for s in &chosen {
        if !matches!(s.as_str(), "ui" | "protocol" | "tool" | "skill" | "state" | "agent") {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slots",
                format!("unknown slot '{s}' (expected ui, protocol, tool, skill, state, agent)"),
            ));
        }
    }

    fs::create_dir_all(root.join("tests")).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, root.display().to_string(), e.to_string())
    })?;
    fs::create_dir_all(root.join("verifiers")).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, root.display().to_string(), e.to_string())
    })?;

    let mut provides = Vec::new();
    let mut manifest = format!(
        "schema_version = 2\n\
         name = \"{name}\"\n\
         version = \"0.1.0\"\n\
         kind = \"package\"\n\
         namespace = \"{ns}\"\n\
         description = \"Starter v2 Impromptu package for {name}.\"\n\
         license = \"Apache-2.0\"\n\
         min_imp_version = \"0.0.1\"\n"
    );
    if chosen.contains("agent") {
        manifest.push_str("default_enabled = false\n");
    }
    if chosen.contains("protocol") {
        provides.push(format!("protocol:{ns}@1"));
    }
    if chosen.contains("state") {
        provides.push(format!("schema:{ns}.summary@1"));
    }
    if !provides.is_empty() {
        manifest.push_str("\n[provides]\nitems = [\n");
        for p in &provides {
            manifest.push_str(&format!("  \"{p}\",\n"));
        }
        manifest.push_str("]\n");
    }
    manifest.push('\n');

    let mut created = Vec::new();
    if chosen.contains("protocol") {
        fs::create_dir_all(root.join("protocol")).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "protocol", e.to_string())
        })?;
        let proto_md = format!("# {name} Protocol\n\nParticipants act according to `{ns}`.\n");
        fs::write(root.join("protocol/PROTOCOL.md"), proto_md).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "protocol/PROTOCOL.md", e.to_string())
        })?;
        created.push("protocol/PROTOCOL.md".to_string());
        manifest.push_str(
            "[slots.protocol]\n\
             instructions = \"protocol/PROTOCOL.md\"\n\
             protocol_version = 1\n\n",
        );
    }

    if chosen.contains("ui") {
        fs::create_dir_all(root.join("ui/dist")).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "ui", e.to_string())
        })?;
        let view_json = serde_json::json!({
            "v": 1,
            "title": name,
            "sources": {
                "summary": { "read": "nodes", "kind": format!("{ns}.summary") }
            },
            "atoms": []
        });
        fs::write(
            root.join("ui/view.json"),
            format!("{}\n", serde_json::to_string_pretty(&view_json).unwrap_or_default()),
        )
        .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, "ui/view.json", e.to_string()))?;
        created.push("ui/view.json".to_string());

        let is_frame = opts.ui_tier == "frame";
        if is_frame {
            fs::write(root.join("ui/dist/app.js"), "// frame entrypoint\n")
                .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, "ui/dist/app.js", e.to_string()))?;
            created.push("ui/dist/app.js".to_string());
        }
        let mut ui_toml = format!(
            "name = \"{ns}\"\n\
             version = \"0.1.0\"\n\
             rpc_version = 1\n\n\
             [capabilities]\n\
             allow = [\"widgets\"]\n\n\
             [[ui.blocks]]\n\
             kind = \"{ns}.board\"\n\
             title = \"{name}\"\n\
             description = \"{name} overview block.\"\n\
             icon = \"layers\"\n\n\
             [ui.blocks.capabilities]\n\
             capabilities = [\"ui.read\", \"state.read:{ns}\"]\n\
             reads = [\"{ns}:summary\"]\n\n\
             [[ui.blocks.representations]]\n\
             paradigm = \"imp.view@1\"\n\
             min_version = 1\n\
             max_version = 1\n\
             display_modes = [\"inline\", \"pane\"]\n\
             offline = \"snapshot\"\n\
             spec_ref = \"ui/view.json\"\n"
        );
        if is_frame {
            ui_toml.push_str(
                "\n[[ui.blocks.representations]]\n\
                 paradigm = \"imp.frame@1\"\n\
                 min_version = 1\n\
                 max_version = 1\n\
                 display_modes = [\"pane\"]\n\
                 offline = \"online_only\"\n\
                 entry = \"ui/dist/app.js\"\n",
            );
        }
        fs::write(root.join("ui/plugin.toml"), ui_toml)
            .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, "ui/plugin.toml", e.to_string()))?;
        created.push("ui/plugin.toml".to_string());

        manifest.push_str("[slots.ui]\nmanifest = \"ui/plugin.toml\"\ntypes_out = \"ui/types.gen.d.ts\"\n");
        if chosen.contains("protocol") {
            manifest.push_str(&format!("protocol_refs = [\"{ns}@1\"]\nrequires_tier1_fallback = true\n"));
        }
        manifest.push('\n');
    }

    if chosen.contains("tool") {
        fs::create_dir_all(root.join("tool/default/bin")).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "tool", e.to_string())
        })?;
        let run_sh = "#!/bin/sh\nset -eu\nwhile IFS= read -r line || [ -n \"$line\" ]; do\n  case \"$line\" in\n    *'plugin/hello'*) printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"rpc_version\":1}}\\n' ;;\n    *'plugin/shutdown'*) break ;;\n  esac\ndone\n";
        let bin_path = root.join("tool/default/bin/run.sh");
        fs::write(&bin_path, run_sh)
            .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, "tool/default/bin/run.sh", e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755));
        }
        let tool_toml = format!(
            "name = \"{ns}_tool_default\"\n\
             version = \"0.1.0\"\n\
             rpc_version = 1\n\
             cmd = [\"bin/run.sh\"]\n\n\
             [capabilities]\n\
             allow = [\"tools\"]\n\n\
             [[tools]]\n\
             name = \"{ns}_ping\"\n\
             description = \"Read-only ping tool.\"\n\
             door = \"read\"\n\
             parameters = {{ type = \"object\", additionalProperties = false, properties = {{}} }}\n"
        );
        fs::write(root.join("tool/default/plugin.toml"), tool_toml).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "tool/default/plugin.toml", e.to_string())
        })?;
        created.push("tool/default/plugin.toml".to_string());
        created.push("tool/default/bin/run.sh".to_string());
        manifest.push_str(
            "[[slots.tool]]\n\
             id = \"default\"\n\
             manifest = \"tool/default/plugin.toml\"\n\n",
        );
    }

    if chosen.contains("skill") {
        let skill_dir = root.join("skill").join(name);
        fs::create_dir_all(&skill_dir).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "skill", e.to_string())
        })?;
        let skill_md = format!(
            "---\n\
             name: {name}\n\
             description: Playbook for the {name} package.\n\
             ---\n\n\
             # {name}\n"
        );
        let rel = format!("skill/{name}/SKILL.md");
        fs::write(root.join(&rel), skill_md)
            .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, rel.clone(), e.to_string()))?;
        created.push(rel.clone());
        manifest.push_str(&format!(
            "[[slots.skill]]\n\
             id = \"{name}\"\n\
             path = \"{rel}\"\n\n"
        ));
    }

    if chosen.contains("state") {
        fs::create_dir_all(root.join("state/schemas/schemas")).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "state", e.to_string())
        })?;
        let schema_json = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["id"],
            "properties": {
                "id": { "type": "string" }
            }
        });
        let rel = "state/schemas/schemas/summary.schema.json";
        fs::write(
            root.join(rel),
            format!("{}\n", serde_json::to_string_pretty(&schema_json).unwrap_or_default()),
        )
        .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, rel, e.to_string()))?;
        created.push(rel.to_string());
        manifest.push_str(&format!(
            "[[slots.state]]\n\
             id = \"schemas\"\n\
             schemas = [\"{rel}\"]\n\n"
        ));
    }

    if chosen.contains("agent") {
        fs::create_dir_all(root.join("agent/default/bin")).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "agent", e.to_string())
        })?;
        let agent_toml = format!(
            "name = \"{ns}_agent_default\"\n\
             version = \"0.1.0\"\n\
             rpc_version = 1\n\
             default_enabled = false\n\
             cmd = [\"bin/run.sh\"]\n\n\
             [capabilities]\n\
             allow = [\"tools\"]\n"
        );
        fs::write(root.join("agent/default/plugin.toml"), agent_toml).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "agent/default/plugin.toml", e.to_string())
        })?;
        fs::write(root.join("agent/default/bin/run.sh"), "#!/bin/sh\nexit 0\n")
            .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, "agent/default/bin/run.sh", e.to_string()))?;
        created.push("agent/default/plugin.toml".to_string());
        created.push("agent/default/bin/run.sh".to_string());
        manifest.push_str(
            "[[slots.agent]]\n\
             id = \"default\"\n\
             role = \"bridge\"\n\
             manifest = \"agent/default/plugin.toml\"\n\
             default_enabled = false\n\n",
        );
    }

    fs::write(root.join("package.toml"), &manifest)
        .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, "package.toml", e.to_string()))?;
    created.push("package.toml".to_string());

    let verify_sh = "#!/bin/sh\nset -eu\nimp pkg validate . --strict\n";
    let verify_path = root.join("verifiers/verify.sh");
    fs::write(&verify_path, verify_sh)
        .map_err(|e| PkgError::at(PkgErrorCode::ManifestInvalid, "verifiers/verify.sh", e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&verify_path, fs::Permissions::from_mode(0o755));
    }
    created.push("verifiers/verify.sh".to_string());

    // Run codegen + strict validation on the scaffolded package so scaffolds never drift!
    let parsed = parse_package_manifest_str(&manifest)?;
    if chosen.contains("ui") || chosen.contains("state") {
        let _ = generate_package_types(&root, &parsed, None, false)?;
        created.push("ui/types.gen.d.ts".to_string());
    }
    let val_opts = ValidateOpts { ring: TrustRing::Ring2, strict: true, ..Default::default() };
    let _ = validate_package_dir(&root, &val_opts, default_ui_validator(), None)?;

    Ok(InitReport {
        name: name.to_string(),
        namespace: ns,
        root,
        slots: chosen.into_iter().collect(),
        files_created: created,
    })
}
