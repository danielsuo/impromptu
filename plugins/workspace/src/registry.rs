//! Atomic sidecar JSON registry storing [`WorkspaceInfo`] in `<root_dir>/registry/<id>.json`.

use crate::backend::{validate_workspace_id, WorkspaceError, WorkspaceInfo};
use impromptu_core::config::write_file_atomic;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Sidecar filesystem registry keeping managed workspace metadata outside source repositories.
#[derive(Debug, Clone)]
pub struct WorkspaceRegistry {
    root_dir: PathBuf,
}

impl WorkspaceRegistry {
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self { root_dir: root_dir.into() }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn registry_dir(&self) -> PathBuf {
        self.root_dir.join("registry")
    }

    fn record_path(&self, id: &str) -> Result<PathBuf, WorkspaceError> {
        let valid = validate_workspace_id(id)?;
        Ok(self.registry_dir().join(format!("{valid}.json")))
    }

    pub fn ensure_private_root(&self) -> Result<(), WorkspaceError> {
        let dir = self.registry_dir();
        let existed = self.root_dir.exists();
        fs::create_dir_all(&dir).map_err(|e| WorkspaceError::Exec {
            backend: "registry".into(),
            message: format!("failed to create {}: {e}", dir.display()),
        })?;
        #[cfg(unix)]
        if !existed {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.root_dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    pub fn contains(&self, id: &str) -> bool {
        self.record_path(id).is_ok_and(|p| p.is_file())
    }

    pub fn save(&self, info: &WorkspaceInfo) -> Result<(), WorkspaceError> {
        self.ensure_private_root()?;
        let path = self.record_path(&info.id)?;
        let bytes = serde_json::to_vec_pretty(info).map_err(|e| WorkspaceError::Exec {
            backend: "registry".into(),
            message: format!("failed to serialize workspace '{}': {e}", info.id),
        })?;
        write_file_atomic(&path, &bytes)
            .map_err(|message| WorkspaceError::Exec { backend: "registry".into(), message })
    }

    pub fn load(&self, id: &str) -> Result<Option<WorkspaceInfo>, WorkspaceError> {
        let path = self.record_path(id)?;
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(WorkspaceError::Exec {
                    backend: "registry".into(),
                    message: format!("failed to read {}: {e}", path.display()),
                });
            }
        };
        let info: WorkspaceInfo =
            serde_json::from_slice(&bytes).map_err(|e| WorkspaceError::Exec {
                backend: "registry".into(),
                message: format!("corrupt workspace record {}: {e}", path.display()),
            })?;
        Ok(Some(info))
    }

    pub fn get(&self, id: &str) -> Result<WorkspaceInfo, WorkspaceError> {
        let _ = validate_workspace_id(id)?;
        self.load(id)?.ok_or_else(|| WorkspaceError::NotFound(id.to_string()))
    }

    pub fn list(&self) -> Result<Vec<WorkspaceInfo>, WorkspaceError> {
        let dir = self.registry_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(WorkspaceError::Exec {
                    backend: "registry".into(),
                    message: format!("failed to read {}: {e}", dir.display()),
                });
            }
        };
        let mut items = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| WorkspaceError::Exec {
                backend: "registry".into(),
                message: format!("failed to iterate {}: {e}", dir.display()),
            })?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(WorkspaceError::Exec {
                        backend: "registry".into(),
                        message: format!("failed to read {}: {e}", path.display()),
                    });
                }
            };
            let info: WorkspaceInfo =
                serde_json::from_slice(&bytes).map_err(|e| WorkspaceError::Exec {
                    backend: "registry".into(),
                    message: format!("corrupt workspace record {}: {e}", path.display()),
                })?;
            items.push(info);
        }
        items.sort_by(|a, b| a.created_at_ms.cmp(&b.created_at_ms).then_with(|| a.id.cmp(&b.id)));
        Ok(items)
    }

    pub fn remove(&self, id: &str) -> Result<bool, WorkspaceError> {
        let path = self.record_path(id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(WorkspaceError::Exec {
                backend: "registry".into(),
                message: format!("failed to remove {}: {e}", path.display()),
            }),
        }
    }
}
