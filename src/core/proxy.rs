use hyper::header::{HeaderMap, HeaderName, HeaderValue, CONNECTION, HOST, UPGRADE, USER_AGENT};
use hyper::{Method, Request, Response, StatusCode, Uri, Version};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::TokioExecutor;
use http_body_util::BodyExt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;
use crate::wasm::runtime::WasmRuntime;
use crate::config::AppConfig;
use crate::core::body::{Body, IdleTimeoutBody, LastActivity};
use crate::core::capture::Capture;
use crate::error::AetherError;
use crate::middleware::Middleware;

/// Attesa massima degli header di risposta, contata dall'ultimo byte di richiesta inviato.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(30);
const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const PLUGIN_HEADER: HeaderName = HeaderName::from_static("x-wasm-processed");

/// Header hop-by-hop: valgono solo per la singola connessione
/// e non devono essere inoltrati, altrimenti si aprono vettori di request smuggling.
const HOP_BY_HOP: [&str; 8] = [
    "connection", "keep-alive", "proxy-connection", "proxy-authenticate",
    "proxy-authorization", "te", "trailer", "transfer-encoding",
];

fn strip_hop_by_hop(headers: &mut HeaderMap) {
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
    headers.remove(UPGRADE);
}

/// Rimuove gli header che solo il proxy può impostare: un client potrebbe falsificarli.
fn strip_proxy_owned(headers: &mut HeaderMap) {
    let spoofable: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("x-forwarded-"))
        .cloned()
        .collect();
    for name in spoofable {
        headers.remove(name);
    }
    headers.remove("forwarded");
    headers.remove("x-real-ip");
    headers.remove(PLUGIN_HEADER);
}

/// `..` (anche percent-encoded) permetterebbe di uscire dal path base di `target_url`.
fn has_parent_segment(path: &str) -> bool {
    path.to_ascii_lowercase()
        .replace("%2e", ".")
        .replace("%2f", "/")
        .replace("%5c", "\\")
        .split(['/', '\\'])
        .any(|segment| segment == "..")
}

/// Rifiuta ciò che il proxy non può inoltrare in modo corretto.
fn check_request(req: &Request<Body>) -> Result<(), AetherError> {
    let reject = |status, reason| Err(AetherError::Rejected(status, reason));
    let headers = req.headers();

    if req.method() == Method::CONNECT {
        return reject(StatusCode::METHOD_NOT_ALLOWED, "CONNECT non supportato da un reverse proxy");
    }
    // Senza questo controllo il WebSocket diventerebbe in silenzio una GET normale.
    let websocket = headers.get_all(UPGRADE).iter()
        .any(|v| v.as_bytes().to_ascii_lowercase().windows(9).any(|w| w == b"websocket"));
    if websocket {
        return reject(StatusCode::NOT_IMPLEMENTED, "WebSocket non supportato");
    }
    if has_parent_segment(req.uri().path()) {
        return reject(StatusCode::BAD_REQUEST, "segmento '..' nel path");
    }
    Ok(())
}


pub struct ProxyHandler {
    client: Client<HttpsConnector<HttpConnector>, Body>,
    wasm_runtime: Option<Arc<WasmRuntime>>,
    target_base: String,
    middlewares: Vec<Arc<dyn Middleware>>,
    pub(crate) capture: Option<Capture>,
    upstream_timeout: Duration,
    body_idle_timeout: Duration,
}

impl ProxyHandler {
    pub fn new(runtime: Option<Arc<WasmRuntime>>, config: AppConfig) -> anyhow::Result<Self> {
        let https = HttpsConnectorBuilder::new()
            // Verificatore del sistema operativo: su Windows le CA radice vengono scaricate su richiesta,
            // leggere solo quelle già installate farebbe fallire certificati validi.
            .with_provider_and_platform_verifier(rustls::crypto::aws_lc_rs::default_provider())?
            .https_or_http()
            .enable_http1()
            .build();

        Ok(Self {
            client: Client::builder(TokioExecutor::new()).build(https),
            wasm_runtime: runtime,
            target_base: config.target_url.trim_end_matches('/').to_string(),
            middlewares: Vec::new(),
            capture: None,
            upstream_timeout: UPSTREAM_TIMEOUT,
            body_idle_timeout: BODY_IDLE_TIMEOUT,
        })
    }

    pub fn with_middleware(mut self, middleware: impl Middleware + 'static) -> Self {
        self.middlewares.push(Arc::new(middleware));
        self
    }

    pub fn with_capture(mut self, capture: Capture) -> Self {
        self.capture = Some(capture);
        self
    }

    pub async fn forward(&self, mut req: Request<Body>, client_addr: SocketAddr) -> Result<Response<Body>, AetherError> {
        check_request(&req)?;

        for mw in &self.middlewares {
            req = mw.handle(req).await?;
        }

        // Prima si rimuovono gli hop-by-hop, poi si iniettano gli header del proxy.
        let headers = req.headers_mut();
        strip_hop_by_hop(headers);
        strip_proxy_owned(headers);
        // hyper reimposta Host dal nuovo URI: quello originale resta in X-Forwarded-Host.
        if let Some(host) = headers.remove(HOST) {
            headers.insert("x-forwarded-host", host);
        }

        let client_ip = HeaderValue::from_str(&client_addr.ip().to_string())
            .expect("un indirizzo IP è sempre un header valido");
        headers.insert("x-forwarded-for", client_ip.clone());
        headers.insert("x-real-ip", client_ip);
        headers.insert("x-forwarded-proto", HeaderValue::from_static("http"));

        if let Some(wasm_runtime) = self.wasm_runtime.clone() {
            let ua_bytes = headers.get(USER_AGENT)
                .map(|v| v.as_bytes().to_vec())
                .unwrap_or_else(|| b"no-agent".to_vec());
            let transformed = tokio::task::spawn_blocking(move || wasm_runtime.execute_plugin(&ua_bytes))
                .await
                .map_err(|_| AetherError::PluginFailure)?
                .map_err(|e| AetherError::WasmRuntime(format!("{e:#}")))?;

            match HeaderValue::from_bytes(&transformed) {
                Ok(v) => { req.headers_mut().insert(PLUGIN_HEADER, v); }
                Err(_) => tracing::warn!("Output del plugin non valido come header, ignorato"),
            }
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

        *req.version_mut() = Version::HTTP_11;

        let activity: LastActivity = Arc::new(Mutex::new(Instant::now()));
        let req = req.map(|body| IdleTimeoutBody::new(body, self.body_idle_timeout, Arc::clone(&activity)).boxed());

        let mut pending = std::pin::pin!(self.client.request(req));
        let mut response = loop {
            // Un upload lungo sposta in avanti la scadenza finché continua a inviare dati.
            let deadline = *activity.lock().unwrap() + self.upstream_timeout;
            match tokio::time::timeout_at(deadline, &mut pending).await {
                Ok(result) => break result?,
                Err(_) if *activity.lock().unwrap() + self.upstream_timeout > Instant::now() => continue,
                Err(_) => return Err(AetherError::Timeout),
            }
        };

        strip_hop_by_hop(response.headers_mut());
        Ok(response.map(|body| {
            let body = body.map_err(Into::into).boxed();
            IdleTimeoutBody::new(body, self.body_idle_timeout, activity).boxed()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::body::full;
    use crate::core::capture::{Event, Exchange, Outcome};
    use crate::core::server::serve;
    use crate::wasm::runtime::tests::{runtime_from_wat, ECHO};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use std::sync::atomic::Ordering;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc::Receiver;

    const CLIENT: &str = "10.1.2.3:5555";

    /// Upstream su socket grezzo: rimanda nel body ciò che ha ricevuto, byte per byte.
    /// `/stall` si blocca a metà risposta, `/silent` non risponde mai.
    async fn spawn_upstream() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
                    loop {
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        got.extend_from_slice(&buf[..n]);
                        let text = String::from_utf8_lossy(&got).into_owned();
                        if n == 0 { return; }
                        let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                        let len = head.lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .map_or(0, |v| v.parse::<usize>().unwrap());
                        let done = if head.contains("transfer-encoding: chunked") { body.ends_with("0\r\n\r\n") } else { body.len() >= len };
                        if done { break; }
                    }
                    let text = String::from_utf8_lossy(&got).into_owned();
                    if text.starts_with("GET /stall") {
                        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\nabc").await.unwrap();
                        std::future::pending::<()>().await;
                    }
                    if text.starts_with("GET /silent") {
                        std::future::pending::<()>().await;
                    }
                    let head = format!("HTTP/1.1 200 OK\r\nx-upstream: 1\r\nconnection: x-secret, close\r\nx-secret: leak\r\ncontent-length: {}\r\n\r\n", got.len());
                    sock.write_all(head.as_bytes()).await.unwrap();
                    sock.write_all(&got).await.unwrap();
                });
            }
        });
        addr
    }

    fn handler(name: &str, plugin: &str, target_url: String) -> ProxyHandler {
        let config = AppConfig { target_url, listen_addr: String::new() };
        let mut handler = ProxyHandler::new(Some(Arc::new(runtime_from_wat(name, plugin))), config).unwrap();
        handler.upstream_timeout = Duration::from_millis(400);
        handler.body_idle_timeout = Duration::from_millis(400);
        handler
    }

    async fn text(res: Response<Body>) -> String {
        String::from_utf8_lossy(&res.into_body().collect().await.unwrap().to_bytes()).into_owned()
    }

    /// Avvia il proxy completo e gli invia byte grezzi, fino alla chiusura della connessione.
    async fn raw(name: &str, request: &str) -> String {
        let upstream = spawn_upstream().await;
        let handler = Arc::new(handler(name, ECHO, format!("http://{upstream}")));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, handler, std::future::pending()));
        let mut sock = TcpStream::connect(addr).await.unwrap();
        sock.write_all(request.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), sock.read_to_end(&mut out)).await
            .expect("il proxy deve chiudere la connessione");
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn forwards_with_sanitized_headers() {
        let upstream = spawn_upstream().await;
        let handler = handler("proxy", ECHO, format!("http://{upstream}/"));

        let req = Request::post("http://ignored.example/a/b?x=1&y=2")
            .header("host", "api.example")
            .header("user-agent", HeaderValue::from_bytes("tester/1.0 caffè".as_bytes()).unwrap())
            .header("x-forwarded-for", "6.6.6.6")
            .header("x-forwarded-port", "666")
            .header("x-forwarded-host", "evil.example")
            .header("forwarded", "for=6.6.6.6")
            .header("connection", "foo")
            .header("foo", "bar")
            .header("keep-alive", "timeout=5")
            .body(full("payload-123"))
            .unwrap();

        let res = handler.forward(req, CLIENT.parse().unwrap()).await.unwrap();
        assert_eq!(res.headers()["x-upstream"], "1");
        assert!(res.headers().get("x-secret").is_none(), "header in Connection della risposta va rimosso");
        assert!(res.headers().get("connection").is_none());

        let body = text(res).await;
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines[0], "POST /a/b?x=1&y=2 HTTP/1.1");
        for expected in [
            "payload-123",
            "x-forwarded-for: 10.1.2.3",
            "x-real-ip: 10.1.2.3",
            "x-forwarded-proto: http",
            "x-forwarded-host: api.example",
            // Byte non-ASCII nello UA non devono far fallire la richiesta.
            "x-wasm-processed: tester/1.0 caffè",
            &format!("host: {upstream}"),
        ] {
            assert!(lines.contains(&expected), "manca {expected}: {body}");
        }
        for forbidden in ["6.6.6.6", "666", "evil.example", "foo: bar", "keep-alive"] {
            assert!(!body.contains(forbidden), "{forbidden} non va inoltrato: {body}");
        }
    }

    #[tokio::test]
    async fn plugin_failure_is_an_error() {
        let handler = handler("proxy_loop", "(loop br 0) i32.const 0", "http://127.0.0.1:1".into());
        let req = Request::get("/").body(full("")).unwrap();
        let err = handler.forward(req, CLIENT.parse().unwrap()).await.unwrap_err();
        assert!(matches!(err, AetherError::WasmRuntime(_)));
    }

    #[tokio::test]
    async fn client_cannot_spoof_plugin_header() {
        let upstream = spawn_upstream().await;
        // Il plugin produce un newline: output non valido come header.
        let handler = handler("newline", "(i32.store8 (local.get $ptr) (i32.const 10)) local.get $len", format!("http://{upstream}"));
        let req = Request::get("/").header("x-wasm-processed", "SPOOFED").body(full("")).unwrap();
        let body = text(handler.forward(req, CLIENT.parse().unwrap()).await.unwrap()).await;
        assert!(!body.contains("SPOOFED"), "{body}");
    }

    #[tokio::test]
    async fn unsupported_requests_are_rejected() {
        let handler = handler("reject", ECHO, "http://127.0.0.1:1/base".into());
        let get = |uri: &str| Request::get(uri);
        let cases = [
            (Request::builder().method("CONNECT").uri("evil.com:443"), 405),
            (get("/ws").header("connection", "Upgrade").header("upgrade", "WebSocket"), 501),
            (get("/../admin"), 400),
            (get("/a/%2E%2e/admin"), 400),
            (get("/..%2fadmin"), 400),
        ];
        for (req, status) in cases {
            let err = handler.forward(req.body(full("")).unwrap(), CLIENT.parse().unwrap()).await.unwrap_err();
            assert_eq!(err.status(), status, "{err}");
        }
        assert!(!has_parent_segment("/a..b/...//c"), "i path legittimi con punti restano validi");
    }

    #[tokio::test]
    async fn ambiguous_length_never_truncates_the_body() {
        let out = raw("clte", "POST /s HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\na\r\n0123456789\r\n0\r\n\r\n").await;
        assert!(out.starts_with("HTTP/1.1 200") && out.contains("0123456789"), "{out}");
        assert!(!out.contains("content-length: 4"), "RFC 9112 §6.1: vale solo Transfer-Encoding: {out}");
    }

    #[tokio::test]
    async fn chunked_upload_is_forwarded() {
        let out = raw("chunked", "POST /s HTTP/1.1\r\nHost: a\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\na\r\n0123456789\r\n0\r\n\r\n").await;
        assert!(out.starts_with("HTTP/1.1 200") && out.contains("0123456789"), "{out}");
    }

    #[tokio::test]
    async fn cleartext_http2_is_refused() {
        let out = raw("h2c", "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await;
        assert!(out.is_empty() || out.starts_with("HTTP/1.1 4"), "{out:?}");
    }

    #[tokio::test]
    async fn stalled_response_body_is_interrupted() {
        let out = raw("stall", "GET /stall HTTP/1.1\r\nHost: a\r\n\r\n").await;
        assert!(out.ends_with("abc"), "{out}");
    }

    #[tokio::test]
    async fn silent_upstream_times_out() {
        let out = raw("silent", "GET /silent HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await;
        assert!(out.starts_with("HTTP/1.1 504"), "{out}");
    }

    #[tokio::test]
    async fn slow_but_active_upload_is_not_interrupted() {
        let upstream = spawn_upstream().await;
        let handler = Arc::new(handler("slow_upload", ECHO, format!("http://{upstream}")));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut sock = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        tokio::spawn(serve(listener, handler, std::future::pending()));
        sock.write_all(b"POST / HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Length: 8\r\n\r\n").await.unwrap();
        // 800 ms in totale: il doppio del timeout, ma senza pause più lunghe di 100 ms.
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            sock.write_all(b"x").await.unwrap();
        }
        let mut out = String::new();
        sock.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200") && out.contains("xxxxxxxx"), "{out}");
    }

    #[tokio::test]
    async fn shutdown_does_not_wait_forever_for_stuck_requests() {
        let upstream = spawn_upstream().await;
        let mut handler = handler("stuck", ECHO, format!("http://{upstream}"));
        handler.upstream_timeout = Duration::from_secs(30);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut sock = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        sock.write_all(b"GET /silent HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
        let stop = tokio::time::sleep(Duration::from_millis(200));
        tokio::time::timeout(Duration::from_secs(5), serve(listener, Arc::new(handler), stop)).await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_completes_when_idle() {
        let handler = Arc::new(handler("shutdown", ECHO, "http://127.0.0.1:1".into()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), serve(listener, handler, async {})).await.unwrap();
    }

    #[tokio::test]
    async fn works_without_plugin() {
        let upstream = spawn_upstream().await;
        let config = AppConfig { target_url: format!("http://{upstream}"), listen_addr: String::new() };
        let handler = ProxyHandler::new(None, config).unwrap();
        let req = Request::get("/a").header("x-wasm-processed", "SPOOFED").body(full("")).unwrap();
        let body = text(handler.forward(req, CLIENT.parse().unwrap()).await.unwrap()).await;
        assert!(body.starts_with("GET /a HTTP/1.1"), "{body}");
        assert!(!body.contains("x-wasm-processed"), "{body}");
    }

    // --- Cattura sul traffico reale ---

    async fn spawn_proxy(handler: ProxyHandler) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, Arc::new(handler), std::future::pending()));
        addr
    }

    /// Timeout lunghi: una disconnessione del client non si confonde con un timeout.
    async fn captured(name: &str, target: SocketAddr) -> (SocketAddr, Receiver<Event>) {
        let (capture, rx) = Capture::channel(64);
        let mut handler = handler(name, ECHO, format!("http://{target}")).with_capture(capture);
        handler.upstream_timeout = Duration::from_secs(30);
        handler.body_idle_timeout = Duration::from_secs(30);
        (spawn_proxy(handler).await, rx)
    }

    async fn finished(rx: &mut Receiver<Event>) -> Exchange {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Event::Finished(exchange) = rx.recv().await.unwrap() {
                    return *exchange;
                }
            }
        }).await.expect("lo scambio deve concludersi")
    }

    async fn connect_and_send(addr: SocketAddr, request: &str) -> TcpStream {
        let mut sock = TcpStream::connect(addr).await.unwrap();
        sock.write_all(request.as_bytes()).await.unwrap();
        sock
    }

    async fn read_all(mut sock: TcpStream) -> String {
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), sock.read_to_end(&mut out)).await
            .expect("il proxy deve chiudere la connessione");
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Upstream che risponde sempre con gli stessi byte.
    async fn spawn_fixed(reply: &'static str) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let _ = sock.read(&mut [0u8; 4096]).await;
                let _ = sock.write_all(reply.as_bytes()).await;
            }
        });
        addr
    }

    /// Upstream che rimanda il body così com'è, in streaming.
    async fn spawn_echo() -> SocketAddr {
        use hyper::{server::conn::http1, service::service_fn};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let echo = service_fn(|req: Request<hyper::body::Incoming>| async {
                    Ok::<_, std::convert::Infallible>(Response::new(req.into_body()))
                });
                tokio::spawn(http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(sock), echo));
            }
        });
        addr
    }

    #[tokio::test]
    async fn large_body_is_identical_with_capture() {
        const SIZE: usize = 10 * 1024 * 1024;
        let (addr, mut rx) = captured("large", spawn_echo().await).await;
        let sent: Vec<u8> = (0..SIZE).map(|i| (i % 251) as u8).collect();
        let client: Client<HttpConnector, Body> = Client::builder(TokioExecutor::new()).build_http();
        let req = Request::post(format!("http://{addr}/")).body(full(sent.clone())).unwrap();
        let got = client.request(req).await.unwrap().into_body().collect().await.unwrap().to_bytes();
        assert!(got == sent, "il body deve arrivare identico");

        let ex = finished(&mut rx).await;
        assert_eq!((ex.request_body.total, ex.response_body.total), (SIZE as u64, SIZE as u64));
        assert!(ex.request_body.truncated() && ex.response_body.truncated());
        assert_eq!(ex.outcome, Outcome::Completed);
    }

    #[tokio::test]
    async fn full_channel_never_blocks_traffic() {
        let upstream = spawn_upstream().await;
        let (capture, _rx) = Capture::channel(1);
        let dropped = capture.dropped();
        let addr = spawn_proxy(handler("full_channel", ECHO, format!("http://{upstream}")).with_capture(capture)).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            for _ in 0..20 {
                let out = read_all(connect_and_send(addr, "GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await).await;
                assert!(out.starts_with("HTTP/1.1 200"), "{out}");
            }
            // 40 eventi, 1 posto nel canale.
            while dropped.load(Ordering::Relaxed) < 39 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(dropped.load(Ordering::Relaxed), 39);
    }

    #[tokio::test]
    async fn client_leaving_mid_response_is_interrupted() {
        let (addr, mut rx) = captured("leave_mid", spawn_upstream().await).await;
        let mut sock = connect_and_send(addr, "GET /stall HTTP/1.1\r\nHost: a\r\n\r\n").await;
        let mut got = Vec::new();
        while !got.ends_with(b"abc") {
            assert_ne!(sock.read_buf(&mut got).await.unwrap(), 0);
        }
        drop(sock);
        let ex = finished(&mut rx).await;
        assert_eq!((ex.status, ex.outcome), (Some(StatusCode::OK), Outcome::Interrupted));
        assert_eq!(ex.response_body.bytes, b"abc");
    }

    #[tokio::test]
    async fn client_leaving_before_response_is_interrupted() {
        let (addr, mut rx) = captured("leave_early", spawn_upstream().await).await;
        let sock = connect_and_send(addr, "GET /silent HTTP/1.1\r\nHost: a\r\n\r\n").await;
        assert!(matches!(rx.recv().await, Some(Event::Started(_))));
        drop(sock);
        let ex = finished(&mut rx).await;
        assert_eq!((ex.status, ex.outcome), (None, Outcome::Interrupted));
    }

    #[tokio::test]
    async fn client_leaving_mid_upload_is_interrupted() {
        let (addr, mut rx) = captured("leave_upload", spawn_upstream().await).await;
        let sock = connect_and_send(addr, "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 100\r\n\r\n0123456789").await;
        assert!(matches!(rx.recv().await, Some(Event::Started(_))));
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(sock);
        assert_eq!(finished(&mut rx).await.outcome, Outcome::Interrupted);
    }

    #[tokio::test]
    async fn bodyless_and_trailer_responses_are_completed() {
        let cases = [
            ("head", "HEAD", "HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\n", 200),
            ("not_modified", "GET", "HTTP/1.1 304 Not Modified\r\n\r\n", 304),
            // Dopo i trailer hyper non interroga più il body: `None` non arriva mai.
            ("trailers", "GET", "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\nx-sum: 1\r\n\r\n", 200),
        ];
        for (name, method, reply, status) in cases {
            let (addr, mut rx) = captured(name, spawn_fixed(reply).await).await;
            read_all(connect_and_send(addr, &format!("{method} / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n")).await).await;
            let ex = finished(&mut rx).await;
            assert_eq!((ex.status.unwrap().as_u16(), ex.outcome), (status, Outcome::Completed), "{name}");
        }
    }

    #[tokio::test]
    async fn proxy_errors_are_recorded() {
        let (addr, mut rx) = captured("backend_down", "127.0.0.1:1".parse().unwrap()).await;
        let out = read_all(connect_and_send(addr, "GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await).await;
        assert!(out.ends_with("\r\n\r\nBad Gateway"), "al client nessun dettaglio interno: {out}");
        let ex = finished(&mut rx).await;
        assert_eq!(ex.status, Some(StatusCode::BAD_GATEWAY));
        let Outcome::Failed(reason) = ex.outcome else { panic!("esito inatteso") };
        assert!(reason.contains("tcp connect error"), "deve dire la causa, non solo 'Network error': {reason}");
    }

    #[tokio::test]
    async fn stalled_backend_is_failed() {
        let upstream = spawn_upstream().await;
        let (capture, mut rx) = Capture::channel(64);
        let addr = spawn_proxy(handler("stall_capture", ECHO, format!("http://{upstream}")).with_capture(capture)).await;
        read_all(connect_and_send(addr, "GET /stall HTTP/1.1\r\nHost: a\r\n\r\n").await).await;
        let ex = finished(&mut rx).await;
        assert!(matches!(ex.outcome, Outcome::Failed(_)));
        assert_eq!(ex.response_body.bytes, b"abc");
    }
}
