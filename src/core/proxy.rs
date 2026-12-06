use hyper::header::{HeaderMap, HeaderName, HeaderValue, CONNECTION, HOST, USER_AGENT};
use hyper::{Body, Client, Request, Response, Uri, client::HttpConnector};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use crate::wasm::runtime::WasmRuntime;
use crate::config::AppConfig;
use crate::error::AetherError;
use crate::middleware::Middleware;

const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(30);

/// Header hop-by-hop (RFC 9110 §7.6.1): valgono solo per la singola connessione
/// e non devono essere inoltrati, altrimenti si aprono vettori di request smuggling.
const HOP_BY_HOP: [&str; 8] = [
    "connection", "keep-alive", "proxy-connection", "proxy-authenticate",
    "proxy-authorization", "te", "trailer", "transfer-encoding",
];

fn strip_hop_by_hop(headers: &mut HeaderMap) {
    // Anche gli header elencati in `Connection` sono hop-by-hop: es. `Connection: X-Forwarded-For`
    // farebbe scartare al prossimo hop l'header che iniettiamo noi.
    let listed: Vec<HeaderName> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in listed {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(name);
    }
    // ponytail: le richieste Upgrade (WebSocket) non sono supportate, l'header viene scartato.
    headers.remove("upgrade");
}

pub struct ProxyHandler {
    client: Client<HttpsConnector<HttpConnector>>,
    wasm_runtime: Arc<WasmRuntime>,
    target_base: String,
    middlewares: Vec<Arc<dyn Middleware>>,
}

impl ProxyHandler {
    pub fn new(runtime: Arc<WasmRuntime>, config: AppConfig) -> Self {
        let https = HttpsConnectorBuilder::new()
            .with_native_roots()
            .https_or_http()
            .enable_http1()
            .build();

        Self {
            client: Client::builder().build(https),
            wasm_runtime: runtime,
            target_base: config.target_url.trim_end_matches('/').to_string(),
            middlewares: Vec::new(),
        }
    }

    pub fn with_middleware(mut self, middleware: impl Middleware + 'static) -> Self {
        self.middlewares.push(Arc::new(middleware));
        self
    }

    pub async fn forward(&self, mut req: Request<Body>, client_addr: SocketAddr) -> Result<Response<Body>, AetherError> {
        for mw in &self.middlewares {
            req = mw.handle(req).await?;
        }

        // Prima si rimuovono gli hop-by-hop, poi si iniettano gli header del proxy.
        let headers = req.headers_mut();
        strip_hop_by_hop(headers);
        headers.remove(HOST); // hyper lo reimposta dal nuovo URI

        // X-Forwarded-*: sovrascriviamo eventuali valori del client (anti-spoofing, proxy di edge).
        let client_ip = HeaderValue::from_str(&client_addr.ip().to_string())
            .expect("un indirizzo IP è sempre un header valido");
        headers.insert("x-forwarded-for", client_ip.clone());
        headers.insert("x-real-ip", client_ip);
        headers.insert("x-forwarded-proto", HeaderValue::from_static("http"));

        // Logica WASM: il lavoro CPU-bound gira fuori dal runtime async.
        let ua_bytes = headers.get(USER_AGENT)
            .map(|v| v.as_bytes().to_vec())
            .unwrap_or_else(|| b"no-agent".to_vec());
        let wasm_runtime = Arc::clone(&self.wasm_runtime);
        let transformed = tokio::task::spawn_blocking(move || wasm_runtime.execute_plugin(&ua_bytes))
            .await
            .map_err(|_| AetherError::PluginFailure)?
            .map_err(|e| AetherError::WasmRuntime(format!("{e:#}")))?;

        match HeaderValue::from_bytes(&transformed) {
            Ok(v) => { req.headers_mut().insert("x-wasm-processed", v); }
            Err(_) => tracing::warn!("Output del plugin non valido come header, ignorato"),
        }

        // Routing verso il target (path e query preservati). Si accetta solo origin-form:
        // per `OPTIONS *` e simili si inoltra a "/" invece di concatenare stringhe arbitrarie.
        let path_query = req.uri().path_and_query()
            .map(|pq| pq.as_str())
            .filter(|s| s.starts_with('/'))
            .unwrap_or("/");
        *req.uri_mut() = format!("{}{}", self.target_base, path_query)
            .parse::<Uri>()
            .map_err(|e| AetherError::Config(format!("URI di destinazione non valido: {e}")))?;

        let mut response = tokio::time::timeout(UPSTREAM_TIMEOUT, self.client.request(req))
            .await
            .map_err(|_| AetherError::Timeout)??;

        strip_hop_by_hop(response.headers_mut());
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::runtime::tests::{runtime_from_wat, ECHO};
    use hyper::service::{make_service_fn, service_fn};
    use hyper::Server;
    use std::convert::Infallible;

    /// Upstream che risponde con URI e header ricevuti, uno per riga.
    async fn spawn_upstream() -> SocketAddr {
        let make = make_service_fn(|_| async {
            Ok::<_, Infallible>(service_fn(|req: Request<Body>| async move {
                let mut body = format!("method={}\nuri={}\n", req.method(), req.uri());
                for (k, v) in req.headers() {
                    body += &format!("{}={}\n", k, String::from_utf8_lossy(v.as_bytes()));
                }
                let received = hyper::body::to_bytes(req.into_body()).await.unwrap();
                body += &format!("body={}\n", String::from_utf8_lossy(&received));
                Ok::<_, Infallible>(Response::builder()
                    .header("x-upstream", "1")
                    .header("connection", "x-secret")
                    .header("x-secret", "leak")
                    .body(Body::from(body))
                    .unwrap())
            }))
        });
        let server = Server::bind(&"127.0.0.1:0".parse().unwrap()).serve(make);
        let addr = server.local_addr();
        tokio::spawn(server);
        addr
    }

    #[tokio::test]
    async fn forwards_with_sanitized_headers() {
        let upstream = spawn_upstream().await;
        let config = AppConfig { target_url: format!("http://{upstream}/"), listen_addr: String::new() };
        let handler = ProxyHandler::new(Arc::new(runtime_from_wat("proxy", ECHO)), config);

        let req = Request::post("http://ignored.example/a/b?x=1&y=2")
            .header("user-agent", HeaderValue::from_bytes("tester/1.0 caffè".as_bytes()).unwrap())
            .header("x-forwarded-for", "6.6.6.6")
            .header("connection", "foo")
            .header("foo", "bar")
            .header("keep-alive", "timeout=5")
            .body(Body::from("payload-123"))
            .unwrap();
        let client: SocketAddr = "10.1.2.3:5555".parse().unwrap();

        let res = handler.forward(req, client).await.unwrap();
        assert_eq!(res.headers()["x-upstream"], "1");
        assert!(res.headers().get("x-secret").is_none(), "header in Connection della risposta va rimosso");
        assert!(res.headers().get("connection").is_none());

        let body = hyper::body::to_bytes(res.into_body()).await.unwrap();
        let body = String::from_utf8_lossy(&body);
        let lines: Vec<&str> = body.lines().collect();
        assert!(lines.contains(&"method=POST"), "{body}");
        assert!(lines.contains(&"body=payload-123"), "{body}");
        assert!(lines.contains(&"uri=/a/b?x=1&y=2"), "{body}");
        assert!(lines.contains(&"x-forwarded-for=10.1.2.3"), "{body}");
        assert!(lines.contains(&"x-real-ip=10.1.2.3"), "{body}");
        assert!(lines.contains(&"x-forwarded-proto=http"), "{body}");
        // Byte non-ASCII nello UA non devono far fallire la richiesta.
        assert!(lines.contains(&"x-wasm-processed=tester/1.0 caffè"), "{body}");
        assert!(lines.contains(&format!("host={upstream}").as_str()), "{body}");
        assert!(!body.contains("foo=bar"), "header in Connection va rimosso: {body}");
        assert!(!body.contains("keep-alive"), "{body}");
    }

    #[tokio::test]
    async fn plugin_failure_is_an_error() {
        let config = AppConfig { target_url: "http://127.0.0.1:1".into(), listen_addr: String::new() };
        let handler = ProxyHandler::new(Arc::new(runtime_from_wat("proxy_loop", "(loop br 0) i32.const 0")), config);
        let req = Request::get("/").body(Body::empty()).unwrap();
        let err = handler.forward(req, "127.0.0.1:1".parse().unwrap()).await.unwrap_err();
        assert!(matches!(err, AetherError::WasmRuntime(_)));
    }
}
