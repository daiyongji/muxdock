use std::{env, error::Error as StdError, path::PathBuf};

use muxdock_broker::{config::BrokerConfig, server};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn StdError>> {
    let config = if let Some(path) = env::args_os().nth(1).map(PathBuf::from) {
        BrokerConfig::load(&path)?
    } else {
        let config = BrokerConfig::default();
        config.validate()?;
        config
    };
    let listener = TcpListener::bind(config.server.listen).await?;
    let local_addr = listener.local_addr()?;
    eprintln!("muxdock-broker listening on {local_addr}");
    server::serve_with_shutdown(listener, config, async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            eprintln!("muxdock-broker failed to install Ctrl+C handler: {error}");
        }
    })
    .await?;
    Ok(())
}
