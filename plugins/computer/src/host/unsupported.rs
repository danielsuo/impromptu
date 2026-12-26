//! Fail-closed `computer_host` stub for targets other than macOS and Linux.

use crate::config::{ComputerConfig, ComputerHostConfig};
use crate::contract::{HostProbeStatus, ERR_BACKEND_UNAVAILABLE};
use crate::host::probe::unsupported_host_probe;
use crate::host::{HostBackend, HostOpenOptions};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

/// Returns an unsupported [`HostProbeStatus`] on platforms without a native
/// `computer_host` driver.
pub async fn probe_host_os(
    enabled: bool,
    _computer: &ComputerConfig,
    _host: &ComputerHostConfig,
    _env: Option<&BTreeMap<String, String>>,
) -> HostProbeStatus {
    unsupported_host_probe(enabled)
}

/// Always fails closed with `E_BACKEND_UNAVAILABLE` on unsupported OSes.
pub async fn open_host_os(
    _opts: HostOpenOptions,
    _cancel: &CancellationToken,
) -> Result<HostBackend, String> {
    Err(format!(
        "{ERR_BACKEND_UNAVAILABLE}: backend=\"host\" (computer_host) is supported only on \
         macOS (14.0+) and Linux (X11/Wayland)"
    ))
}
