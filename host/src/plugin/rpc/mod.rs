//! Typed `core::rpc` contract definitions (`MethodSpec`, `rpc_version`, and the 6 solidified
//! plugin contracts) shared across the host, `imp`, `ui`, and all out-of-process plugins.

mod catalog;
mod methods;
mod payloads;
mod peer;

pub use catalog::*;
pub use methods::*;
pub use payloads::*;
pub use peer::*;
