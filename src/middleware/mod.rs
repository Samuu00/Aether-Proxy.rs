use async_trait::async_trait;
use hyper::{Request, Body};
use crate::error::AetherError; 

#[async_trait]
pub trait Middleware: Send + Sync {
    /// Ok(Request)` per passare al prossimo middleware/backend.
    /// Err(AetherError)` per un errore fatale di sistema (500).
    async fn handle(&self, req: Request<Body>) -> Result<Request<Body>, AetherError>;
}

/// Semplice middleware per loggare le richieste in ingresso
pub struct LoggerMiddleware;

#[async_trait]
impl Middleware for LoggerMiddleware {
    async fn handle(&self, req: Request<Body>) -> Result<Request<Body>, AetherError> {
        tracing::info!("Richiesta in ingresso: {} {}", req.method(), req.uri());
        Ok(req)
    }
}