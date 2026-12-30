//! Bundled UI skill markdown (`clients/web/skills/construct-view/SKILL.md`) and zero-plugin-dep
//! registration into `Context` turn plugin state (`skills.bundled`).

use impromptu_core::agent::model::{insert_turn_plugin_state, read_turn_plugin_state};
use impromptu_core::Context;
use serde::{Deserialize, Deserializer, Serialize};
use serde_yaml::Value as Yaml;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SkillOverlayMode {
    #[default]
    Replace,
    Append,
}

impl SkillOverlayMode {
    fn is_replace(&self) -> bool {
        matches!(self, Self::Replace)
    }

    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "replace" => Ok(Self::Replace),
            "append" => Ok(Self::Append),
            other => Err(format!("invalid skill mode '{other}': expected 'replace' or 'append'")),
        }
    }
}

/// Full `packages/skills::Skill` wire DTO (superset of `impromptu_core::pkg::SkillMeta`
/// preserving invocation flags, overlays, policy lists, license, metadata, and inline body).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ParsedSkill {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) description: String,
    #[serde(default, skip_serializing_if = "SkillOverlayMode::is_replace")]
    pub(crate) mode: SkillOverlayMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description_append: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) overlay_paths: Vec<PathBuf>,
    pub(crate) version: Option<String>,
    pub(crate) author: Option<String>,
    pub(crate) license: Option<String>,
    pub(crate) disable_model_invocation: bool,
    pub(crate) user_invoked: bool,
    pub(crate) allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) deny_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) deny_arg_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) tasks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) verifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) require_verifiers_for: Vec<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) dependencies: Vec<String>,
    pub(crate) context: Option<String>,
    pub(crate) hooks: Vec<String>,
    pub(crate) compatibility: Option<String>,
    pub(crate) metadata: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) body: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct BundledSkills {
    paths: Vec<PathBuf>,
    skills: Vec<ParsedSkill>,
}

impl BundledSkills {
    const KEY: &'static str = "skills.bundled";
}


#[derive(Deserialize)]
#[serde(untagged)]
enum ScalarVal {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Other(serde::de::IgnoredAny),
}

impl ScalarVal {
    fn into_string(self) -> Option<String> {
        match self {
            Self::Str(s) => Some(s.trim().into()),
            Self::Int(n) => Some(n.to_string()),
            Self::Float(n) => Some(n.to_string()),
            Self::Bool(b) => Some(b.to_string()),
            Self::Other(_) => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StringOrSeq {
    Seq(Vec<ScalarVal>),
    Str(String),
    Other(serde::de::IgnoredAny),
}

impl StringOrSeq {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::Seq(q) => q.into_iter().filter_map(ScalarVal::into_string).collect(),
            Self::Str(s) => {
                s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(Into::into).collect()
            }
            Self::Other(_) => vec![],
        }
    }
}

fn de_opt_scalar<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<ScalarVal>::deserialize(d)?.and_then(ScalarVal::into_string))
}

fn de_str_list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::<StringOrSeq>::deserialize(d)?.map_or_else(Vec::new, StringOrSeq::into_vec))
}

fn de_bool_strict<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(matches!(Option::<Yaml>::deserialize(d)?, Some(Yaml::Bool(true))))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SkillFrontmatter {
    #[serde(deserialize_with = "de_opt_scalar")]
    name: Option<String>,
    #[serde(deserialize_with = "de_opt_scalar")]
    description: Option<String>,
    #[serde(default)]
    mode: Option<Yaml>,
    #[serde(
        rename = "description-append",
        alias = "description_append",
        deserialize_with = "de_opt_scalar"
    )]
    description_append: Option<String>,
    #[serde(deserialize_with = "de_opt_scalar")]
    version: Option<String>,
    #[serde(alias = "authors", deserialize_with = "de_opt_scalar")]
    author: Option<String>,
    #[serde(deserialize_with = "de_opt_scalar")]
    license: Option<String>,
    #[serde(deserialize_with = "de_opt_scalar")]
    context: Option<String>,
    #[serde(deserialize_with = "de_opt_scalar")]
    compatibility: Option<String>,
    #[serde(rename = "disable-model-invocation", deserialize_with = "de_bool_strict")]
    disable_model_invocation: bool,
    #[serde(rename = "user-invoked", deserialize_with = "de_bool_strict")]
    user_invoked: bool,
    #[serde(rename = "model-invoked")]
    _model_invoked: Option<Yaml>,
    #[serde(rename = "allowed-tools", alias = "allowed_tools", deserialize_with = "de_str_list")]
    allowed_tools: Vec<String>,
    #[serde(rename = "deny-tools", alias = "deny_tools", deserialize_with = "de_str_list")]
    deny_tools: Vec<String>,
    #[serde(
        rename = "deny-arg-patterns",
        alias = "deny_arg_patterns",
        deserialize_with = "de_str_list"
    )]
    deny_arg_patterns: Vec<String>,
    #[serde(deserialize_with = "de_str_list")]
    roles: Vec<String>,
    #[serde(deserialize_with = "de_str_list")]
    paths: Vec<String>,
    #[serde(deserialize_with = "de_str_list")]
    tasks: Vec<String>,
    #[serde(deserialize_with = "de_str_list")]
    verifiers: Vec<String>,
    #[serde(
        rename = "require-verifiers-for",
        alias = "require_verifiers_for",
        deserialize_with = "de_str_list"
    )]
    require_verifiers_for: Vec<String>,
    #[serde(deserialize_with = "de_str_list")]
    tags: Vec<String>,
    #[serde(deserialize_with = "de_str_list")]
    dependencies: Vec<String>,
    #[serde(deserialize_with = "de_str_list")]
    hooks: Vec<String>,
    metadata: HashMap<String, ScalarVal>,
    #[serde(flatten)]
    extra: BTreeMap<String, ScalarVal>,
}

fn split_fm(raw: &str) -> Result<(&str, &str), &'static str> {
    raw.trim_start()
        .strip_prefix("---")
        .ok_or("missing YAML frontmatter")?
        .split_once("\n---")
        .ok_or("unclosed YAML frontmatter")
}

fn parse_skill_markdown(path: impl AsRef<Path>, raw: &str) -> Result<ParsedSkill, String> {
    let p = path.as_ref().to_path_buf();
    let fm: SkillFrontmatter = serde_yaml::from_str::<Option<SkillFrontmatter>>(split_fm(raw)?.0)
        .map_err(|e| format!("YAML error in {}: {e}", p.display()))?
        .unwrap_or_default();
    let mode = match fm.mode {
        None | Some(Yaml::Null) => SkillOverlayMode::Replace,
        Some(Yaml::String(s)) => {
            SkillOverlayMode::parse(&s).map_err(|e| format!("{}: {e}", p.display()))?
        }
        Some(other) => {
            return Err(format!(
                "{}: invalid skill mode {other:?}: expected 'replace' or 'append'",
                p.display()
            ));
        }
    };
    let description_append = fm.description_append.filter(|s| !s.is_empty());
    let fallback_name =
        p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()).unwrap_or("skill");
    let mut metadata: HashMap<String, String> =
        fm.metadata.into_iter().filter_map(|(k, v)| v.into_string().map(|val| (k, val))).collect();
    metadata
        .extend(fm.extra.into_iter().filter_map(|(k, v)| v.into_string().map(|val| (k, val))));
    Ok(ParsedSkill {
        name: fm.name.filter(|n| !n.is_empty()).unwrap_or_else(|| fallback_name.into()),
        path: p,
        description: fm.description.unwrap_or_default(),
        mode,
        description_append,
        overlay_paths: Vec::new(),
        version: fm.version,
        author: fm.author,
        license: fm.license,
        disable_model_invocation: fm.disable_model_invocation,
        user_invoked: fm.user_invoked,
        allowed_tools: fm.allowed_tools,
        deny_tools: fm.deny_tools,
        deny_arg_patterns: fm.deny_arg_patterns,
        roles: fm.roles,
        paths: fm.paths,
        tasks: fm.tasks,
        verifiers: fm.verifiers,
        require_verifiers_for: fm.require_verifiers_for,
        tags: fm.tags,
        dependencies: fm.dependencies,
        context: fm.context,
        hooks: fm.hooks,
        compatibility: fm.compatibility,
        metadata,
        body: None,
    })
}

struct BundledUiSkill {
    path: &'static str,
    markdown: &'static str,
}

const BUNDLED_UI_SKILLS: &[BundledUiSkill] = &[BundledUiSkill {
    path: "clients/web/skills/construct-view/SKILL.md",
    markdown: include_str!("../skills/construct-view/SKILL.md"),
}];

pub(crate) fn register_bundled_ui_skills(ctx: &mut Context) {
    let mut ex = read_turn_plugin_state(ctx, BundledSkills::KEY)
        .as_ref()
        .and_then(|v| serde_json::from_value::<BundledSkills>(v.clone()).ok())
        .unwrap_or_default();
    for entry in BUNDLED_UI_SKILLS {
        if let Ok(mut skill) = parse_skill_markdown(entry.path, entry.markdown) {
            if !ex.skills.iter().any(|s| s.name == skill.name) {
                // Bundled markdown is compiled in via `include_str!` and may not
                // exist on disk at runtime; clear `path` so `skills` injects the
                // embedded body inline instead of hinting `read_file`.
                skill.path = std::path::PathBuf::new();
                skill.body = Some(entry.markdown.to_string());
                ex.skills.push(skill);
            }
        }
    }
    if let Ok(val) = serde_json::to_value(&ex) {
        insert_turn_plugin_state(ctx, BundledSkills::KEY.to_string(), val);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_skills as sk;

    #[test]
    fn bundled_ui_skills_register_and_match_skills_plugin_parity() {
        assert_eq!(BundledSkills::KEY, sk::BundledSkills::KEY);
        for entry in BUNDLED_UI_SKILLS {
            assert!(
                entry.markdown.len() < 12_000,
                "{} exceeds 12_000 B limit",
                entry.path
            );
            let ui_parsed = parse_skill_markdown(entry.path, entry.markdown).unwrap();
            let pl_parsed = sk::parse_skill_markdown(entry.path, entry.markdown).unwrap();
            assert_eq!(
                serde_json::to_value(&ui_parsed).unwrap(),
                serde_json::to_value(&pl_parsed).unwrap(),
            );
        }
        let mut ctx = Context::new();
        register_bundled_ui_skills(&mut ctx);
        register_bundled_ui_skills(&mut ctx);
        let round_tripped: sk::BundledSkills =
            serde_json::from_value(read_turn_plugin_state(&ctx, sk::BundledSkills::KEY).unwrap())
                .unwrap();
        assert_eq!(round_tripped.skills.len(), BUNDLED_UI_SKILLS.len());
        assert_eq!(round_tripped.skills[0].name, "construct-view");
        assert!(round_tripped.skills[0].path.as_os_str().is_empty());
        assert!(round_tripped.skills[0].body.as_deref().is_some_and(|b| !b.is_empty()));
    }
}
