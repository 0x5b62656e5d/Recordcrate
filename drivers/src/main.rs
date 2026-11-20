use drivers::handler::{self, State};
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    drivers::logging::init();
    log::info!("Driver helper {} started", env!("CARGO_PKG_VERSION"));

    let state: State = State::default();
    protocol::server::serve(move |method, params| {
        handler::handle(Arc::clone(&state), method, params)
    })
    .await
    .map_err(anyhow::Error::from_boxed)?;
    log::info!("Driver helper stopped");

    Ok(())
}
