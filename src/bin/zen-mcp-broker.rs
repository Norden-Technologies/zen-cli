//! Local HTTP broker entry point.
//!
//! Listens on `ZEN_MCP_HOST:ZEN_MCP_PORT` (default `127.0.0.1:8765`), requires
//! `ZEN_MCP_TOKEN` on privileged routes, and relays commands between the MCP
//! server and the Zen browser bridge script.
//!
//! Setting `ZEN_MCP_SHUTDOWN_ON_STDIN_EOF=1` makes the broker exit cleanly
//! when its stdin closes -- useful when a supervisor owns the process and for
//! end-to-end tests that need a graceful (profile-flushing) shutdown.

#![forbid(unsafe_code)]

use std::sync::Arc;
use zen_mcp::broker::handlers::{Broker, BrokerConfig};
use zen_mcp::broker::server::{shutdown_for, BrokerServer};
use zen_mcp::broker::BrokerState;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = match BrokerConfig::from_env() {
        Ok(config) => config,
        Err(message) => {
            eprintln!("zen-mcp-broker: {message}");
            std::process::exit(2);
        }
    };
    let broker = Arc::new(Broker::new(
        Arc::new(BrokerState::new()),
        config.token.clone(),
    ));
    let listener = BrokerServer::bind(&config)?;
    eprintln!(
        "zen-mcp-broker listening on http://{}:{}",
        config.host, config.port
    );
    let shutdown = shutdown_for(
        std::env::var_os("ZEN_MCP_SHUTDOWN_ON_STDIN_EOF").is_some(),
        listener.local_addr()?,
    );
    Arc::new(BrokerServer::new(broker)).run_until(listener, shutdown)?;
    Ok(())
}
