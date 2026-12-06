mod core;
mod wasm;
mod middleware;
mod config;
mod error;

use anyhow::Context;
use hyper::service::{make_service_fn, service_fn};
use hyper::{Body, Response, Server};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::{error, info, Level};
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
        ProxyHandler::new(runtime, app_config)
            .with_middleware(crate::middleware::LoggerMiddleware)
    );

    // 4. Server Logic
    let make_svc = make_service_fn(move |conn: &hyper::server::conn::AddrStream| {
        let h = Arc::clone(&handler);
        let client_addr = conn.remote_addr();
        async move {
            Ok::<_, anyhow::Error>(service_fn(move |req| {
                let h = Arc::clone(&h);
                let client_addr = client_addr;
                async move {
                    match h.forward(req, client_addr).await {
                        Ok(res) => Ok::<_, anyhow::Error>(res),
                        Err(e) => {
                            // Il dettaglio resta nei log: al client solo lo status, per non esporre interni.
                            error!("Proxy Error: {:?}", e);
                            let status = e.status();
                            let mut res = Response::new(Body::from(
                                status.canonical_reason().unwrap_or("Gateway Error"),
                            ));
                            *res.status_mut() = status;
                            Ok(res)
                        }
                    }
                }
            }))
        }
    });

    // Timeout sulla lettura degli header: protegge da slowloris (connessioni tenute aperte a vuoto).
    let server = Server::try_bind(&addr)
        .with_context(|| format!("Impossibile ascoltare su {addr}"))?
        .http1_header_read_timeout(std::time::Duration::from_secs(10))
        .serve(make_svc);
    
    let graceful = server.with_graceful_shutdown(async {
        tokio::signal::ctrl_c()
            .await
            .expect("Errore nell'attesa del segnale ctrl-c");
        info!("Ricevuto segnale di spegnimento, arresto del server in corso...");
    });

    info!("AetherProxy in ascolto su http://{}", addr);

    if let Err(e) = graceful.await {
        error!("Errore fatale del server: {}", e);
    }

    Ok(())
}