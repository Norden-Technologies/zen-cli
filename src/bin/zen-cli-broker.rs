//! Local HTTP broker entry point.
//!
//! Listens on `ZEN_CLI_HOST:ZEN_CLI_PORT` (default `127.0.0.1:8765`), requires
//! `ZEN_CLI_TOKEN` on privileged routes, and relays commands between the CLI
//! and the Zen browser bridge script.
//!
//! Setting `ZEN_CLI_SHUTDOWN_ON_STDIN_EOF=1` makes the broker exit cleanly
//! when its stdin closes -- useful when a supervisor owns the process and for
//! end-to-end tests that need a graceful (profile-flushing) shutdown.

#![forbid(unsafe_code)]

use std::sync::Arc;
use zen_cli::broker::handlers::{Broker, BrokerConfig};
use zen_cli::broker::server::{shutdown_for, BrokerServer};
use zen_cli::broker::BrokerState;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = match BrokerConfig::from_env() {
        Ok(config) => config,
        Err(message) => {
            eprintln!("zen-cli-broker: {message}");
            std::process::exit(2);
        }
    };
    let broker = Arc::new(Broker::new(
        Arc::new(BrokerState::new()),
        config.token.clone(),
    ));
    let listener = BrokerServer::bind(&config)?;
    eprintln!(
        "zen-cli-broker listening on http://{}:{}",
        config.host, config.port
    );
    let shutdown = shutdown_for(
        std::env::var_os("ZEN_CLI_SHUTDOWN_ON_STDIN_EOF").is_some(),
        listener.local_addr()?,
    );
    Arc::new(BrokerServer::new(broker)).run_until(listener, shutdown)?;
    Ok(())
}
