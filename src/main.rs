use aether_proxy::{config::AppConfig, engine::Engine};
use anyhow::Context;
use clap::Parser;
use std::path::PathBuf;
use tracing::{info, Level};
use tracing_subscriber::FmtSubscriber;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Percorso al file di configurazione
    #[arg(short, long, default_value = "config.yaml")]
    config: String,

    /// Percorso al plugin WASM compilato (facoltativo)
    #[arg(short, long)]
    wasm: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let subscriber = FmtSubscriber::builder()
        .json()
        .with_max_level(Level::INFO)
        .finish();
    tracing::subscriber::set_global_default(subscriber)?;

    info!("AetherProxy: Inizializzazione in corso...");

    let args = Args::parse();
    let config = AppConfig::load(&args.config)
        .with_context(|| format!("Errore nel caricamento del file {}", args.config))?;

    let engine = Engine::start(config, args.wasm, None).await?;
    tokio::signal::ctrl_c().await.context("Errore nell'attesa del segnale ctrl-c")?;
    info!("Ricevuto segnale di spegnimento, arresto del server in corso...");
    engine.stop().await;
    Ok(())
}
