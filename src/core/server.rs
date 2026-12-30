use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use std::convert::Infallible;
use std::future::Future;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tracing::{debug, error, warn};

use crate::core::body::{full, Body};
use crate::core::proxy::ProxyHandler;
use crate::error::describe;

/// Protegge da slowloris e chiude le connessioni keep-alive lasciate inattive.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Attesa massima delle richieste in corso allo spegnimento.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 10_000 });

/// Accetta connessioni finché `shutdown` non si completa, poi drena quelle attive.
pub async fn serve(listener: TcpListener, handler: Arc<ProxyHandler>, shutdown: impl Future<Output = ()>) {
    let graceful = GracefulShutdown::new();
    let mut connections = JoinSet::new();
    let mut shutdown = std::pin::pin!(shutdown);

    loop {
        let (stream, client_addr) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(conn) => conn,
                // Il client se n'è andato prima dell'accept: non deve rallentare gli altri.
                Err(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) => continue,
                Err(e) => {
                    // Es. troppi file aperti: una pausa evita di girare a vuoto sull'errore.
                    error!("Accept fallita: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            Some(_) = connections.join_next() => continue,
            () = &mut shutdown => break,
        };

        let handler = Arc::clone(&handler);
        let service = service_fn(move |req| respond(Arc::clone(&handler), req, client_addr));
        // Solo HTTP/1.1: l'HTTP/2 in chiaro non viene accettato.
        let conn = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADER_READ_TIMEOUT)
            .serve_connection(TokioIo::new(stream), service);
        let conn = graceful.watch(conn);
        connections.spawn(async move {
            if let Err(e) = conn.await {
                debug!("Connessione con {client_addr} chiusa: {e}");
            }
        });
    }

    drop(listener);
    if tokio::time::timeout(SHUTDOWN_GRACE, graceful.shutdown()).await.is_err() {
        warn!("Richieste ancora in corso dopo {SHUTDOWN_GRACE:?}: connessioni interrotte");
    }
    // Interrompe le connessioni rimaste e aspetta che siano davvero chiuse.
    connections.shutdown().await;
}

async fn respond(
    handler: Arc<ProxyHandler>,
    req: Request<Incoming>,
    client_addr: SocketAddr,
) -> Result<Response<Body>, Infallible> {
    let mut req = req.map(|body| body.map_err(Into::into).boxed());
    let recording = handler.capture.as_ref().and_then(|c| c.begin(&req, client_addr));
    if let Some(rec) = &recording {
        req = req.map(|body| rec.request_body(body));
    }

    let res = handler.forward(req, client_addr).await.unwrap_or_else(|e| {
        // Il dettaglio resta nei log: al client solo lo status, per non esporre interni.
        error!("Proxy Error: {e:?}");
        if let Some(rec) = &recording {
            rec.fail(describe(&e));
        }
        let status = e.status();
        let mut res = Response::new(full(status.canonical_reason().unwrap_or("Gateway Error")));
        *res.status_mut() = status;
        res
    });
    Ok(match &recording {
        Some(rec) => rec.response(res),
        None => res,
    })
}
