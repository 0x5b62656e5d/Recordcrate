#[tokio::main]
async fn main() -> anyhow::Result<()> {
    drivers::logging::init();
    log::info!("Driver helper {} started", env!("CARGO_PKG_VERSION"));

    protocol::server::serve(drivers::handler::handle)
        .await
        .map_err(anyhow::Error::from_boxed)?;
    log::info!("Driver helper stopped");

    Ok(())
}
