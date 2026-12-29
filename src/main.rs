mod core;
mod wasm;
mod middleware;
mod config;
mod error;

use anyhow::Context;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tracing::{info, Level};
use tracing_subscriber::FmtSubscriber;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Percorso al file di configurazione
    #[arg(short, long, default_value = "config.yaml")]
    config: String,

    /// Percorso al plugin WASM compilato
    #[arg(short, long)]
    wasm: String,
}

use crate::config::AppConfig;
use crate::core::proxy::ProxyHandler;
use crate::wasm::runtime::WasmRuntime;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Logging Setup
    let subscriber = FmtSubscriber::builder()
        .json()
        .with_max_level(Level::INFO)
        .finish();
    tracing::subscriber::set_global_default(subscriber)?;

    info!("AetherProxy: Inizializzazione in corso...");

    let args = Args::parse();

    // 1. Config Loading
    // Carichiamo l'URL target e l'indirizzo dal file definito negli argomenti CLI
    let app_config = AppConfig::load(&args.config)
        .with_context(|| format!("Errore nel caricamento del file {}", args.config))?;
    
    let addr: SocketAddr = app_config.listen_addr.parse()
        .context("Indirizzo di ascolto non valido nel config")?;

    // 2. Wasm Runtime Setup
    let wasm_path = std::path::PathBuf::from(&args.wasm);

    let runtime = Arc::new(WasmRuntime::new(wasm_path)?);
    
    // 3. ProxyHandler Setup
    // Passiamo la configurazione all'handler così sa dove inoltrare
    let handler = Arc::new(
        ProxyHandler::new(runtime, app_config)?
            .with_middleware(crate::middleware::LoggerMiddleware)
    );

    // 4. Server Logic
    let listener = TcpListener::bind(addr).await
        .with_context(|| format!("Impossibile ascoltare su {addr}"))?;
    info!("AetherProxy in ascolto su http://{}", listener.local_addr()?);

    core::server::serve(listener, handler, async {
        tokio::signal::ctrl_c()
            .await
            .expect("Errore nell'attesa del segnale ctrl-c");
        info!("Ricevuto segnale di spegnimento, arresto del server in corso...");
    }).await;

    Ok(())
}
