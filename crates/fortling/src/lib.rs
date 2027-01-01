//! fortling: the daemon and the client side of its API. The binary in `main.rs`
//! is the CLI; this library is shared with the tests.

pub mod activity;
pub mod agent_cli;
pub mod attach;
pub mod daemon;
pub mod egress;
pub mod fetch;
pub mod helpers;
pub mod images;
pub mod preview;
pub mod sandbox;
pub mod server;
pub mod terminal;
pub mod user_files;

use std::sync::Arc;

use fortling_driver::Registry;

/// The drivers this build ships. The fake driver is only registered when
/// `FORTLING_ENABLE_FAKE_DRIVER=1`, for end-to-end tests without a runtime.
pub fn default_registry() -> anyhow::Result<Registry> {
    let mut r = Registry::new();
    // Docker may be started after the daemon: connect when first used.
    r.register_lazy("docker", || {
        Ok(Arc::new(fortling_driver_docker::DockerDriver::connect()?))
    });
    if let Some(Err(e)) = r.connect("docker") {
        tracing::warn!("{e}");
    }
    if std::env::var("FORTLING_ENABLE_FAKE_DRIVER").as_deref() == Ok("1") {
        tracing::warn!("fake driver enabled (tests only): sandboxes are simulated");
        r.register(Arc::new(fortling_driver_fake::FakeDriver::default()));
    }
    Ok(r)
}

pub use fortling_client as client;
pub use fortling_client::paths;
