use anyhow::Context;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tracing::{error, info};

use crate::config::AppConfig;
use crate::core::capture::Capture;
use crate::core::proxy::ProxyHandler;
use crate::core::server::serve;
use crate::middleware::LoggerMiddleware;
use crate::wasm::runtime::WasmRuntime;

pub struct Engine{
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>
}

impl Engine{
    pub async fn start(config: AppConfig, wasm: Option<PathBuf>, capture: Option<Capture>) -> anyhow::Result<Self> {
        config.validate()?;
        let addr: SocketAddr = config.listen_addr.parse()
            .context("Indirizzo di ascolto non valido")?;
        let runtime = wasm.map(WasmRuntime::new).transpose()?.map(Arc::new);

        let mut handler = ProxyHandler::new(runtime, config)?.with_middleware(LoggerMiddleware);
        if let Some(capture) = capture {
            handler = handler.with_capture(capture);
        }

        let listener = TcpListener::bind(addr).await
            .with_context(|| format!("Impossibile ascoltare su {addr}"))?;
        let addr = listener.local_addr()?;
        info!("AetherProxy in ascolto su http://{addr}");

        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(serve(listener, Arc::new(handler), async{
            let _ = stopped.await;
        }));
        Ok(Self { addr, stop, task })
    }

    pub fn local_addr(&self) -> SocketAddr { self.addr }
    
    pub async fn stop(self){
        let _ = self.stop.send(());
        if let Err(e) = self.task.await {
            error!("Il server è terminato in modo anomalo: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    fn config(addr: &str) -> AppConfig {
        AppConfig { target_url: "http://127.0.0.1:1".into(), listen_addr: addr.into() }
    }

    /// Prima riga della risposta: il backend è spento, quindi ci si aspetta un 502.
    async fn status(addr: SocketAddr) -> String {
        let mut sock = TcpStream::connect(addr).await.unwrap();
        sock.write_all(b"GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut out = String::new();
        sock.read_to_string(&mut out).await.unwrap();
        out.lines().next().unwrap_or_default().to_string()
    }

    #[tokio::test]
    async fn restarts_on_the_same_port() {
        let mut addr = "127.0.0.1:0".to_string();
        for _ in 0..3 {
            let engine = Engine::start(config(&addr), None, None).await.unwrap();
            addr = engine.local_addr().to_string();
            assert!(status(engine.local_addr()).await.contains("502"));
            engine.stop().await;
            assert!(TcpStream::connect(&addr).await.is_err());
        }
    }

    #[tokio::test]
    async fn busy_port_is_a_clear_error() {
        let first = Engine::start(config("127.0.0.1:0"), None, None).await.unwrap();
        let addr = first.local_addr();
        let err = Engine::start(config(&addr.to_string()), None, None).await.err().unwrap();
        assert!(format!("{err:#}").contains(&addr.to_string()), "{err:#}");
        assert!(status(addr).await.contains("502"), "il primo motore resta attivo");
    }

    #[tokio::test]
    async fn invalid_config_does_not_start() {
        let bad = AppConfig { target_url: "httpbin.org".into(), listen_addr: "127.0.0.1:0".into() };
        assert!(Engine::start(bad, None, None).await.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stop_waits_for_aborted_connections() {
        use crate::core::capture::{Event, Outcome};
        // Accetta la connessione (backlog) ma non risponde mai.
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = AppConfig {
            target_url: format!("http://{}", silent.local_addr().unwrap()),
            listen_addr: "127.0.0.1:0".into(),
        };
        let (capture, mut rx) = Capture::channel(8);
        let engine = Engine::start(config, None, Some(capture)).await.unwrap();
        let mut sock = TcpStream::connect(engine.local_addr()).await.unwrap();
        sock.write_all(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
        assert!(matches!(rx.recv().await, Some(Event::Started(_))));
        engine.stop().await;
        // `try_recv`: lo scambio dev'essere già chiuso quando `stop` ritorna.
        let Ok(Event::Finished(ex)) = rx.try_recv() else { panic!("connessione ancora viva dopo stop") };
        assert_eq!(ex.outcome, Outcome::Interrupted);
    }
}
