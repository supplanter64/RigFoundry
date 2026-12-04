use rig_core::Storage;
use rig_server::{serve, RigEngine};
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let storage = Storage::new(Storage::default_root())?;
    let engine = RigEngine::new(storage)?;
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| engine.config.lock().lan_port);
    let bind: SocketAddr = format!("0.0.0.0:{}", port).parse()?;

    let ui_dir = std::env::var("RIGBUILDER_UI_DIR")
        .ok()
        .map(PathBuf::from)
        .or_else(|| {
            let p = PathBuf::from("ui/dist");
            if p.exists() { Some(p) } else { None }
        });

    serve(engine, bind, ui_dir).await
}
