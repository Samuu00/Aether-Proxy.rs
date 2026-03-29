use hyper::{Body, Client, Request, Response, Uri, client::HttpConnector};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use std::sync::Arc;
use crate::wasm::runtime::WasmRuntime;
use crate::config::AppConfig;
use crate::error::AetherError;
use crate::middleware::Middleware;
use std::net::SocketAddr;

pub struct ProxyHandler {
    client: Client<HttpsConnector<HttpConnector>>,
    wasm_runtime: Arc<WasmRuntime>,
    config: AppConfig,
    middlewares: Vec<Arc<dyn Middleware>>,
}

impl ProxyHandler {
    pub fn new(runtime: Arc<WasmRuntime>, config: AppConfig) -> Self {
        let https = HttpsConnectorBuilder::new()
            .with_native_roots()
            .https_or_http()
            .enable_http1()
            .build();

        let client = Client::builder().build(https);

        Self {
            client,
            wasm_runtime: runtime,
            config,
            middlewares: Vec::new(),
        }
    }

    pub fn with_middleware(mut self, middleware: impl Middleware + 'static) -> Self {
        self.middlewares.push(Arc::new(middleware));
        self
    }

    pub async fn forward(&self, mut req: Request<Body>, client_addr: SocketAddr) -> Result<Response<Body>, AetherError> {
        // Applica i middleware
        for mw in &self.middlewares {
            req = mw.handle(req).await?;
        }

        // Header Injection (X-Forwarded-*)
        let client_ip = client_addr.ip().to_string();
        if let Ok(val) = client_ip.parse() {
            req.headers_mut().insert("X-Forwarded-For", val);
        }
        if let Ok(val) = client_ip.parse() {
            req.headers_mut().insert("X-Real-IP", val);
        }
        if let Ok(val) = "http".parse() {
            req.headers_mut().insert("X-Forwarded-Proto", val);
        }

        // Logica WASM
        let ua_bytes = req.headers().get("user-agent")
            .map(|v| v.as_bytes().to_vec())
            .unwrap_or_else(|| b"no-agent".to_vec());

        // Eseguiamo il plugin scaricando il lavoro CPU-intensivo su un thread separato
        let wasm_runtime = Arc::clone(&self.wasm_runtime);
        let transformed = tokio::task::spawn_blocking(move || {
            wasm_runtime.execute_plugin(&ua_bytes)
        })
        .await
        .map_err(|_| AetherError::PluginFailure)?
        .map_err(|e| AetherError::WasmRuntime(e.to_string()))?;

        if let Ok(ua_str) = std::str::from_utf8(&transformed) {
            req.headers_mut().insert("X-Wasm-Processed", ua_str.parse().map_err(|_| AetherError::PluginFailure)?);
        }

        // Routing Dinamico dal Config (Preserving Path and Query)
        let target_base = self.config.target_url.trim_end_matches('/');
        let incoming_path_query = req.uri().path_and_query().map(|pq| pq.as_str()).unwrap_or("");
        
        let target_uri_str = format!("{}{}", target_base, incoming_path_query);
        *req.uri_mut() = target_uri_str.parse::<Uri>()
            .map_err(|_| AetherError::Config("Invalid URI in config".to_string()))?;
        
        req.headers_mut().remove("host");

        // Richiesta con Timeout
        let response_future = self.client.request(req);
        let response = tokio::time::timeout(std::time::Duration::from_secs(30), response_future)
            .await
            .map_err(|_| AetherError::Timeout)?;

        Ok(response?)
    }
}