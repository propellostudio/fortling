//! The per-sandbox egress proxy.
//!
//! It runs next to a sandbox (for Docker, as a sidecar container on the sandbox's
//! internal network) and is the sandbox's only way out. See [`server`] for what it
//! does with DNS, HTTPS and HTTP, and [`protocol`] for how the daemon controls it.
//! Nothing here depends on a container runtime.

pub mod dns;
pub mod policy;
pub mod protocol;
pub mod server;
pub mod sni;
pub mod subst;
pub mod tls;

pub use protocol::{Config, Event, FromProxy, ToProxy};
pub use server::{Bound, Dialer, Proxy};
