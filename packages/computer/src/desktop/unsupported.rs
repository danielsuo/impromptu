//! Fail-closed non-Linux stub for the isolated Linux virtual `desktop` backend.

use super::{DesktopBackend, DesktopOpenOptions};
use crate::contract::{DesktopProbeStatus, ERR_BACKEND_UNAVAILABLE};

pub(super) fn open(opts: &DesktopOpenOptions) -> Result<DesktopBackend, String> {
    Err(format!(
        "{ERR_BACKEND_UNAVAILABLE}: backend 'desktop' (driver '{}') requires Linux \
         (current OS: {})",
        opts.driver.as_str(),
        std::env::consts::OS
    ))
}

pub(super) fn probe() -> DesktopProbeStatus {
    DesktopProbeStatus {
        supported: false,
        available: false,
        driver: None,
        x11_available: false,
        wayland_available: false,
        xvfb: None,
        wayland_compositor: None,
        grim: None,
        wtype: None,
        atspi_available: false,
        network_namespace_available: false,
        namespace_backend: None,
        remediation: Some(format!(
            "Isolated virtual desktop backend requires Linux (current OS: {}).",
            std::env::consts::OS
        )),
    }
}
