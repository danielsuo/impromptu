//! Pure skill slot metadata (`SkillMeta`, zero I/O, no `core::skill` module).

use super::error::{PkgError, PkgErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Environment variable name enabling strict host-global skill-path isolation.
pub const SKILLS_ISOLATED_ENV: &str = "IMP_SKILLS_ISOLATED";

/// Environment variable name disabling host-global user skill directories.
pub const NO_USER_SKILLS_ENV: &str = "IMP_NO_USER_SKILLS";

/// Pure metadata describing a packaged or drop-in `SKILL.md` entry (`specs/packages.md` §2.7).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillMeta {
    pub name: String,
    pub description: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
}

impl SkillMeta {
    pub fn validate(&self) -> Result<(), PkgError> {
        let name = self.name.trim();
        if name.is_empty()
            || name.len() > 64
            || self.name.chars().any(char::is_control)
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "skill.name",
                format!("invalid skill name '{}'", self.name),
            ));
        }
        let desc = self.description.trim();
        if desc.is_empty() || desc.len() > 1024 || self.description.chars().any(char::is_control) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "skill.description",
                "skill description must be 1..=1024 chars without control chars",
            ));
        }
        let p = self.path.as_str();
        if p.is_empty()
            || p != p.trim()
            || p.len() > 255
            || p.starts_with('/')
            || p.contains('\\')
            || p.chars().any(char::is_control)
            || p.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
            || !p.ends_with(".md")
        {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "skill.path",
                format!("invalid skill markdown path '{}'", self.path),
            ));
        }
        if let Some(hint) = &self.argument_hint {
            if hint.trim().is_empty() || hint.len() > 256 || hint.chars().any(char::is_control) {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "skill.argument_hint",
                    "skill argument_hint must be 1..=256 chars without control chars",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_meta_validates_confined_markdown_paths() {
        let valid = SkillMeta {
            name: "race".into(),
            description: "Run blinded k-way candidate races.".into(),
            path: "skill/race/SKILL.md".into(),
            tags: vec!["race".into()],
            argument_hint: Some("<scope_id>".into()),
        };
        valid.validate().unwrap();

        let bad_path = SkillMeta { path: "../escape/SKILL.md".into(), ..valid.clone() };
        assert_eq!(bad_path.validate().unwrap_err().code, PkgErrorCode::ManifestInvalid);

        let bad_ctl = SkillMeta { path: "skill/race/SKILL.md\n".into(), ..valid };
        assert_eq!(bad_ctl.validate().unwrap_err().code, PkgErrorCode::ManifestInvalid);
    }
}
