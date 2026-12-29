//! Deterministic package parse, validation, and lifecycle error codes (`specs/packages.md` §3.9).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

/// All 14 deterministic fail-closed package error codes (`E_PKG_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
pub enum PkgErrorCode {
    #[serde(rename = "E_PKG_MANIFEST_INVALID")]
    ManifestInvalid,
    #[serde(rename = "E_PKG_RESERVED_NAME")]
    ReservedName,
    #[serde(rename = "E_PKG_ARCHIVE_UNSAFE")]
    ArchiveUnsafe,
    #[serde(rename = "E_PKG_DIGEST_MISMATCH")]
    DigestMismatch,
    #[serde(rename = "E_PKG_SLOT_VIOLATION")]
    SlotViolation,
    #[serde(rename = "E_PKG_SCOPE_ESCAPE")]
    ScopeEscape,
    #[serde(rename = "E_PKG_OVERLAY_DENIED")]
    OverlayDenied,
    #[serde(rename = "E_PKG_SCHEMA_INVALID")]
    SchemaInvalid,
    #[serde(rename = "E_PKG_UNSATISFIED_REQ")]
    UnsatisfiedReq,
    #[serde(rename = "E_PKG_PROVIDES_UNBACKED")]
    ProvidesUnbacked,
    #[serde(rename = "E_PKG_DEP_CYCLE")]
    DepCycle,
    #[serde(rename = "E_PKG_REQUIRED_BY")]
    RequiredBy,
    #[serde(rename = "E_PKG_TARGET_MISMATCH")]
    TargetMismatch,
    #[serde(rename = "E_PKG_CODEGEN_STALE")]
    CodegenStale,
}

impl PkgErrorCode {
    pub const ALL: &'static [Self] = &[
        Self::ManifestInvalid,
        Self::ReservedName,
        Self::ArchiveUnsafe,
        Self::DigestMismatch,
        Self::SlotViolation,
        Self::ScopeEscape,
        Self::OverlayDenied,
        Self::SchemaInvalid,
        Self::UnsatisfiedReq,
        Self::ProvidesUnbacked,
        Self::DepCycle,
        Self::RequiredBy,
        Self::TargetMismatch,
        Self::CodegenStale,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ManifestInvalid => "E_PKG_MANIFEST_INVALID",
            Self::ReservedName => "E_PKG_RESERVED_NAME",
            Self::ArchiveUnsafe => "E_PKG_ARCHIVE_UNSAFE",
            Self::DigestMismatch => "E_PKG_DIGEST_MISMATCH",
            Self::SlotViolation => "E_PKG_SLOT_VIOLATION",
            Self::ScopeEscape => "E_PKG_SCOPE_ESCAPE",
            Self::OverlayDenied => "E_PKG_OVERLAY_DENIED",
            Self::SchemaInvalid => "E_PKG_SCHEMA_INVALID",
            Self::UnsatisfiedReq => "E_PKG_UNSATISFIED_REQ",
            Self::ProvidesUnbacked => "E_PKG_PROVIDES_UNBACKED",
            Self::DepCycle => "E_PKG_DEP_CYCLE",
            Self::RequiredBy => "E_PKG_REQUIRED_BY",
            Self::TargetMismatch => "E_PKG_TARGET_MISMATCH",
            Self::CodegenStale => "E_PKG_CODEGEN_STALE",
        }
    }

    pub const fn code(self) -> &'static str {
        self.as_str()
    }
}

impl fmt::Display for PkgErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured fail-closed error returned by pure `core::pkg` validators and host hooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PkgError {
    pub code: PkgErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl PkgError {
    pub fn new(code: PkgErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), path: None }
    }

    pub fn at(code: PkgErrorCode, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), path: Some(path.into()) }
    }
}

impl fmt::Display for PkgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(p) => write!(f, "{} ({p}): {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

impl std::error::Error for PkgError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_fourteen_error_codes_roundtrip_and_format() {
        assert_eq!(PkgErrorCode::ALL.len(), 14);
        for &code in PkgErrorCode::ALL {
            let s = code.as_str();
            assert!(s.starts_with("E_PKG_"), "unexpected prefix: {s}");
            let v = serde_json::to_value(code).unwrap();
            assert_eq!(v, serde_json::Value::String(s.to_string()));
            let back: PkgErrorCode = serde_json::from_value(v).unwrap();
            assert_eq!(back, code);
        }
        let err = PkgError::at(PkgErrorCode::SlotViolation, "slots.ui.cmd", "cmd forbidden");
        assert!(err.to_string().contains("E_PKG_SLOT_VIOLATION (slots.ui.cmd): cmd forbidden"));
    }
}
