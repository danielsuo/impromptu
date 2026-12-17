//! `SKILL.md` YAML frontmatter parser, skill representation, and prompt formatter.

use serde::{Deserialize, Serialize};
use serde_yaml::Value as Yaml;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Skill {
    pub name: String,
    pub path: PathBuf,
    pub description: String,
    pub version: Option<String>,
    pub author: Option<String>,
    pub license: Option<String>,
    pub disable_model_invocation: bool,
    pub user_invoked: bool,
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_arg_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_verifiers_for: Vec<String>,
    pub tags: Vec<String>,
    pub dependencies: Vec<String>,
    pub context: Option<String>,
    pub hooks: Vec<String>,
    pub compatibility: Option<String>,
    pub metadata: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl Skill {
    pub fn is_model_invocable(&self) -> bool {
        !self.disable_model_invocation && !self.user_invoked
    }

    pub fn is_user_invocable(&self) -> bool {
        self.user_invoked || !self.disable_model_invocation
    }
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
            Self::Str(s) => s
                .split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(Into::into)
                .collect(),
            Self::Other(_) => vec![],
        }
    }
}

fn de_opt_scalar<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<ScalarVal>::deserialize(d)?.and_then(ScalarVal::into_string))
}

fn de_str_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::<StringOrSeq>::deserialize(d)?.map_or_else(Vec::new, StringOrSeq::into_vec))
}

fn de_bool_strict<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(matches!(
        Option::<Yaml>::deserialize(d)?,
        Some(Yaml::Bool(true))
    ))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SkillFrontmatter {
    #[serde(deserialize_with = "de_opt_scalar")]
    name: Option<String>,
    #[serde(deserialize_with = "de_opt_scalar")]
    description: Option<String>,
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
    #[serde(
        rename = "disable-model-invocation",
        deserialize_with = "de_bool_strict"
    )]
    disable_model_invocation: bool,
    #[serde(rename = "user-invoked", deserialize_with = "de_bool_strict")]
    user_invoked: bool,
    #[serde(rename = "model-invoked")]
    _model_invoked: Option<Yaml>,
    #[serde(
        rename = "allowed-tools",
        alias = "allowed_tools",
        deserialize_with = "de_str_list"
    )]
    allowed_tools: Vec<String>,
    #[serde(
        rename = "deny-tools",
        alias = "deny_tools",
        deserialize_with = "de_str_list"
    )]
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

pub fn parse_skill_markdown(path: impl AsRef<Path>, raw: &str) -> Result<Skill, String> {
    let p = path.as_ref().to_path_buf();
    let fm: SkillFrontmatter = serde_yaml::from_str::<Option<SkillFrontmatter>>(split_fm(raw)?.0)
        .map_err(|e| format!("YAML error in {}: {e}", p.display()))?
        .unwrap_or_default();
    let fallback_name = p
        .parent()
        .and_then(|d| d.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("skill");
    let mut metadata: HashMap<String, String> = fm
        .metadata
        .into_iter()
        .filter_map(|(k, v)| v.into_string().map(|val| (k, val)))
        .collect();
    metadata.extend(
        fm.extra
            .into_iter()
            .filter_map(|(k, v)| v.into_string().map(|val| (k, val))),
    );
    Ok(Skill {
        name: fm
            .name
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| fallback_name.into()),
        path: p,
        description: fm.description.unwrap_or_default(),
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

pub(crate) fn parse_skill_markdown_with_body(
    path: impl AsRef<Path>,
    raw: &str,
) -> Result<(Skill, String), String> {
    let p = path.as_ref();
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let skill = parse_skill_markdown(p, trimmed)?;
    let (_, after_delim) = split_fm(trimmed)?;
    let body = match after_delim.split_once('\n') {
        Some((close_tail, rest)) if close_tail.trim().is_empty() => rest.trim(),
        Some(_) => {
            return Err(format!(
                "malformed closing YAML frontmatter fence in {}",
                p.display()
            ));
        }
        None if after_delim.trim().is_empty() => "",
        None => {
            return Err(format!(
                "malformed closing YAML frontmatter fence in {}",
                p.display()
            ));
        }
    };
    Ok((skill, body.to_string()))
}

pub(crate) fn read_skill_md(p: &Path) -> Option<Skill> {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|r| parse_skill_markdown(p, &r).ok())
}

pub(crate) fn is_skill_md(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n == "SKILL.md")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedSkill {
    pub skill: Skill,
    pub origin: String,
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

pub(crate) fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}

pub(crate) fn trunc(s: &str, max: usize) -> &str {
    s.char_indices()
        .nth(max)
        .map_or(s, |(e, _)| s[..e].trim_end())
}

pub(crate) fn compact(raw: &str) -> String {
    let s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 160 {
        format!("{}...", trunc(&s, 157))
    } else {
        s
    }
}

pub(crate) fn src_str(s: &Skill) -> String {
    if s.path.as_os_str().is_empty() {
        "inline".into()
    } else {
        s.path.display().to_string()
    }
}

pub fn render_skills_prompt(skills: &[Skill]) -> String {
    let inv: Vec<_> = skills.iter().filter(|s| s.is_model_invocable()).collect();
    if inv.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n### Available Skills\n");
    for s in &inv {
        let d = compact(&s.description);
        let pfx = if s.path.as_os_str().is_empty() {
            ""
        } else {
            "path: "
        };
        out.push_str(&format!("- {}: {} ({pfx}{})\n", s.name, d, src_str(s)));
    }
    out
}
