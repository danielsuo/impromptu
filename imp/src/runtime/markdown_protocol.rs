//! Zero-code `PROTOCOL.md` adapter implementing pure [`impromptu_core::protocol::Protocol`]
//! (`specs/packages.md` §§2.4, 3.1, 7.3 `W4.1a`; `specs/agentic-calculus.md` §4.2).

use super::inbox_binder::validate_namespace_for_ring;
use impromptu_core::pkg::{
    sha256_hex_bytes, validate_archive_rel_path, validate_package_namespace, PackageManifest,
    PkgError, PkgErrorCode, TrustRing, MAX_PROTOCOL_INSTRUCTIONS_BYTES,
};
use impromptu_core::protocol::{Action, Binding, Event, Protocol, MAX_PROTOCOL_TARGET_BYTES};
use impromptu_core::types::AgentId;
use std::fs::{self, OpenOptions};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Prefix for immutable `ac.protocol` snapshot identifiers (kept outside `core/`, `INV-AC-01`).
pub const PROTOCOL_SNAPSHOT_ID_PREFIX: &str = "ac_proto:sha256:";

/// Maximum decimal digits in `u64::MAX` (`18446744073709551615`).
const MAX_U64_DIGITS: usize = 20;

#[derive(Debug)]
enum AgentIdSource {
    Fixed(AgentId),
    Sequential { prefix: String, next: AtomicU64 },
}

impl AgentIdSource {
    fn sequential(prefix: &str) -> Result<Self, PkgError> {
        if !AgentId::is_valid_str(prefix) || prefix.len() + MAX_U64_DIGITS > AgentId::MAX_LEN {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "agent_id_prefix",
                format!(
                    "invalid AgentId prefix '{prefix}': expected 1..={} ASCII [A-Za-z0-9._-] starting with alphanumeric",
                    AgentId::MAX_LEN - MAX_U64_DIGITS
                ),
            ));
        }
        Ok(Self::Sequential {
            prefix: prefix.to_string(),
            next: AtomicU64::new(1),
        })
    }

    fn mint(&self) -> AgentId {
        match self {
            Self::Fixed(id) => id.clone(),
            Self::Sequential { prefix, next } => {
                let seq = next.fetch_add(1, Ordering::Relaxed);
                // Safe by construction: `prefix` passed `AgentId::is_valid_str` and
                // `prefix.len() + MAX_U64_DIGITS <= AgentId::MAX_LEN`.
                AgentId::new(format!("{prefix}{seq}"))
                    .expect("validated sequential AgentId prefix")
            }
        }
    }
}

fn validate_instructions_bytes(bytes: Vec<u8>, field: &str) -> Result<String, PkgError> {
    if bytes.len() > MAX_PROTOCOL_INSTRUCTIONS_BYTES {
        return Err(PkgError::at(
            PkgErrorCode::SchemaInvalid,
            field,
            format!(
                "PROTOCOL.md exceeds MAX_PROTOCOL_INSTRUCTIONS_BYTES ({MAX_PROTOCOL_INSTRUCTIONS_BYTES} B)"
            ),
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        PkgError::at(
            PkgErrorCode::SchemaInvalid,
            field,
            "PROTOCOL.md must be valid UTF-8",
        )
    })?;
    if text.contains('\0') {
        return Err(PkgError::at(
            PkgErrorCode::SchemaInvalid,
            field,
            "PROTOCOL.md must not contain NUL bytes",
        ));
    }
    Ok(text)
}

/// Opens and reads a regular, non-symlink `PROTOCOL.md` with a streaming cap of
/// `MAX_PROTOCOL_INSTRUCTIONS_BYTES + 1` bytes so oversized files fail loud without
/// truncating or buffering unbounded data.
fn read_bounded_regular_file(path: &Path, field: &str) -> Result<String, PkgError> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            field,
            format!("failed to stat '{}': {err}", path.display()),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            field,
            format!(
                "PROTOCOL.md '{}' must be a regular non-symlink file",
                path.display()
            ),
        ));
    }

    let file = OpenOptions::new().read(true).open(path).map_err(|err| {
        PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            field,
            format!("failed to open '{}': {err}", path.display()),
        )
    })?;
    let opened_meta = file.metadata().map_err(|err| {
        PkgError::at(
            PkgErrorCode::SchemaInvalid,
            field,
            format!("failed to inspect opened '{}': {err}", path.display()),
        )
    })?;
    if !opened_meta.file_type().is_file() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            field,
            format!(
                "PROTOCOL.md '{}' must be a regular non-symlink file",
                path.display()
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Verify the opened descriptor matches the exact non-symlink inode checked above
        // (O_NOFOLLOW/O_NONBLOCK via nix is deferred until W4.1b lifts the imp/src nix guard).
        if (meta.dev(), meta.ino()) != (opened_meta.dev(), opened_meta.ino()) {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                field,
                format!(
                    "PROTOCOL.md '{}' changed between stat and open",
                    path.display()
                ),
            ));
        }
    }
    if opened_meta.len() > MAX_PROTOCOL_INSTRUCTIONS_BYTES as u64 {
        return Err(PkgError::at(
            PkgErrorCode::SchemaInvalid,
            field,
            format!(
                "PROTOCOL.md ({} B) exceeds MAX_PROTOCOL_INSTRUCTIONS_BYTES ({MAX_PROTOCOL_INSTRUCTIONS_BYTES})",
                opened_meta.len()
            ),
        ));
    }

    let cap = (MAX_PROTOCOL_INSTRUCTIONS_BYTES + 1) as u64;
    let mut buf = Vec::with_capacity(
        usize::try_from(opened_meta.len())
            .unwrap_or(MAX_PROTOCOL_INSTRUCTIONS_BYTES)
            .min(MAX_PROTOCOL_INSTRUCTIONS_BYTES),
    );
    file.take(cap).read_to_end(&mut buf).map_err(|err| {
        PkgError::at(
            PkgErrorCode::SchemaInvalid,
            field,
            format!("failed to read '{}': {err}", path.display()),
        )
    })?;
    validate_instructions_bytes(buf, field)
}

/// Resolves `rel` strictly inside `root`, rejecting traversal and any symlinked
/// intermediate directory or leaf.
fn resolve_confined_no_symlink(root: &Path, rel: &str, field: &str) -> Result<PathBuf, PkgError> {
    let clean = validate_archive_rel_path(rel)?;
    let canon_root = fs::canonicalize(root).map_err(|err| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            field,
            format!("failed to resolve root '{}': {err}", root.display()),
        )
    })?;
    let mut cur = canon_root.clone();
    let components: Vec<_> = Path::new(&clean).components().collect();
    if components.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            field,
            "relative PROTOCOL.md path must not be empty",
        ));
    }
    for (idx, comp) in components.iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                field,
                format!("relative path '{rel}' contains non-normal segment"),
            ));
        };
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|err| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                field,
                format!("missing referenced path '{clean}': {err}"),
            )
        })?;
        let is_last = idx + 1 == components.len();
        if meta.file_type().is_symlink() {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                field,
                format!("referenced path '{clean}' must not traverse symlinks"),
            ));
        }
        if !is_last && !meta.file_type().is_dir() {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                field,
                format!("intermediate component in '{clean}' must be a directory"),
            ));
        }
        if is_last && !meta.file_type().is_file() {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                field,
                format!("referenced file '{clean}' must be a regular non-symlink file"),
            ));
        }
    }
    if !cur.starts_with(&canon_root) {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            field,
            format!("referenced path '{clean}' escapes root"),
        ));
    }
    Ok(cur)
}

/// Zero-code, `Store`-free [`Protocol`] wrapping a plain `PROTOCOL.md` document.
///
/// `bind()` returns the full Markdown as `Binding.pinned_instructions` with zero extra
/// move tools (`tools: vec![]`); `on(&event)` always returns `vec![]`.
#[derive(Debug)]
pub struct MarkdownProtocol {
    namespace: String,
    trust_ring: TrustRing,
    pinned_instructions: String,
    sha256: String,
    source_path: Option<PathBuf>,
    agent_id_source: AgentIdSource,
}

impl MarkdownProtocol {
    /// Constructs a [`MarkdownProtocol`] from in-memory Markdown with a fixed [`AgentId`]
    /// and default drop-in provenance [`TrustRing::Ring3a`].
    pub fn new(
        namespace: impl Into<String>,
        instructions: impl Into<String>,
        agent_id: AgentId,
    ) -> Result<Self, PkgError> {
        Self::build(
            namespace.into(),
            TrustRing::Ring3a,
            instructions.into(),
            None,
            AgentIdSource::Fixed(agent_id),
        )
    }

    /// Constructs a [`MarkdownProtocol`] with an explicit server-derived [`TrustRing`].
    pub fn with_ring(
        namespace: impl Into<String>,
        trust_ring: TrustRing,
        instructions: impl Into<String>,
        agent_id: AgentId,
    ) -> Result<Self, PkgError> {
        Self::build(
            namespace.into(),
            trust_ring,
            instructions.into(),
            None,
            AgentIdSource::Fixed(agent_id),
        )
    }

    /// Constructs a [`MarkdownProtocol`] that mints distinct monotonic [`AgentId`]s
    /// (`<prefix>1`, `<prefix>2`, …) on each [`Protocol::bind`] call.
    pub fn with_minting_prefix(
        namespace: impl Into<String>,
        instructions: impl Into<String>,
        prefix: &str,
    ) -> Result<Self, PkgError> {
        Self::build(
            namespace.into(),
            TrustRing::Ring3a,
            instructions.into(),
            None,
            AgentIdSource::sequential(prefix)?,
        )
    }

    fn build(
        namespace: String,
        trust_ring: TrustRing,
        instructions: String,
        source_path: Option<PathBuf>,
        agent_id_source: AgentIdSource,
    ) -> Result<Self, PkgError> {
        validate_namespace_for_ring(&namespace, trust_ring).map_err(|msg| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "namespace", msg)
        })?;
        let pinned_instructions =
            validate_instructions_bytes(instructions.into_bytes(), "slots.protocol.instructions")?;
        let sha256 = sha256_hex_bytes(pinned_instructions.as_bytes());
        Ok(Self {
            namespace,
            trust_ring,
            pinned_instructions,
            sha256,
            source_path,
            agent_id_source,
        })
    }

    /// Loads a standalone `PROTOCOL.md` file with an explicit server-derived [`TrustRing`].
    pub fn load_file_with_ring(
        namespace: impl Into<String>,
        trust_ring: TrustRing,
        path: &Path,
        agent_id: AgentId,
    ) -> Result<Self, PkgError> {
        let namespace = namespace.into();
        validate_namespace_for_ring(&namespace, trust_ring).map_err(|msg| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "namespace", msg)
        })?;
        let text = read_bounded_regular_file(path, "slots.protocol.instructions")?;
        Self::build(
            namespace,
            trust_ring,
            text,
            Some(path.to_path_buf()),
            AgentIdSource::Fixed(agent_id),
        )
    }

    /// Loads a standalone `PROTOCOL.md` file stamped with [`TrustRing::Ring3a`].
    pub fn load_file(
        namespace: impl Into<String>,
        path: &Path,
        agent_id: AgentId,
    ) -> Result<Self, PkgError> {
        Self::load_file_with_ring(namespace, TrustRing::Ring3a, path, agent_id)
    }

    /// Loads `manifest.slots.protocol.instructions` strictly confined inside `pkg_dir`
    /// (rejecting traversal and symlinked ancestors/leaves).
    pub fn load_from_package_dir(
        pkg_dir: &Path,
        manifest: &PackageManifest,
        trust_ring: TrustRing,
        agent_id: AgentId,
    ) -> Result<Self, PkgError> {
        validate_namespace_for_ring(&manifest.namespace, trust_ring).map_err(|msg| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "namespace", msg)
        })?;
        let rel = manifest
            .slots
            .protocol
            .as_ref()
            .and_then(|slot| slot.instructions.as_deref())
            .ok_or_else(|| {
                PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "slots.protocol.instructions",
                    format!(
                        "package '{}' does not declare [slots.protocol].instructions",
                        manifest.name
                    ),
                )
            })?;
        let resolved =
            resolve_confined_no_symlink(pkg_dir, rel, "slots.protocol.instructions")?;
        let text = read_bounded_regular_file(&resolved, "slots.protocol.instructions")?;
        Self::build(
            manifest.namespace.clone(),
            trust_ring,
            text,
            Some(resolved),
            AgentIdSource::Fixed(agent_id),
        )
    }

    /// Loads a bare `protocols/<namespace>.md` drop-in (`specs/packages.md` §3.1),
    /// deriving and validating `<namespace>` and stamping [`TrustRing::Ring3a`].
    pub fn load_drop_in(
        protocols_dir: &Path,
        file_name: &str,
        agent_id: AgentId,
    ) -> Result<Self, PkgError> {
        if file_name.contains('/') || file_name.contains('\\') {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                "protocols",
                format!("drop-in '{file_name}' must be a single file name directly under protocols/"),
            ));
        }
        let stem = file_name.strip_suffix(".md").ok_or_else(|| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "protocols",
                format!("drop-in '{file_name}' must end with '.md'"),
            )
        })?;
        validate_package_namespace(stem, false, false, &[])?;
        let resolved = resolve_confined_no_symlink(protocols_dir, file_name, "protocols")?;
        let text = read_bounded_regular_file(&resolved, "protocols")?;
        Self::build(
            stem.to_string(),
            TrustRing::Ring3a,
            text,
            Some(resolved),
            AgentIdSource::Fixed(agent_id),
        )
    }

    /// Switches this adapter to mint sequential [`AgentId`]s (`<prefix>1`, `<prefix>2`, …).
    pub fn with_agent_id_prefix(mut self, prefix: &str) -> Result<Self, PkgError> {
        self.agent_id_source = AgentIdSource::sequential(prefix)?;
        Ok(self)
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub const fn trust_ring(&self) -> TrustRing {
        self.trust_ring
    }

    pub fn instructions(&self) -> &str {
        &self.pinned_instructions
    }

    pub fn instructions_sha256(&self) -> &str {
        &self.sha256
    }

    /// Returns the deterministic `ac_proto:sha256:<64-lower-hex>` identifier for the
    /// loaded `PROTOCOL.md` bytes (matching `imp/src/pkg/verify.rs`).
    pub fn snapshot_id(&self) -> String {
        format!("{PROTOCOL_SNAPSHOT_ID_PREFIX}{}", self.sha256)
    }

    /// Returns `true` when `PROTOCOL.md` exceeds the recommended 8 KiB soft target
    /// (`MAX_PROTOCOL_TARGET_BYTES`) while remaining within the 16 KiB hard cap.
    pub fn exceeds_soft_target(&self) -> bool {
        self.pinned_instructions.len() > MAX_PROTOCOL_TARGET_BYTES
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }
}

impl Protocol for MarkdownProtocol {
    fn bind(&self) -> Binding {
        Binding {
            agent_id: self.agent_id_source.mint(),
            pinned_instructions: self.pinned_instructions.clone(),
            tools: Vec::new(),
        }
    }

    fn on(&self, _event: &Event) -> Vec<Action> {
        Vec::new()
    }
}
