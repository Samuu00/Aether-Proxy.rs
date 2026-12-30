# Fase 1: codice da scrivere

Provato il 30/12/2026: 34 test verdi, clippy senza avvisi. Piano: [2026-12-30-fase-1-motore-osservabile.md](superpowers/plans/2026-12-30-fase-1-motore-osservabile.md).

Prima di iniziare:

```powershell
git switch -c fase-1-motore
```

## Parte A: la registrazione degli scambi

### 1. Nuovo file `src/core/capture.rs`

```rust
use http_body_util::BodyExt;
use hyper::body::{Body as HttpBody, Bytes, Frame, SizeHint};
use hyper::{HeaderMap, Method, Request, Response, StatusCode, Uri};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{ready, Context, Poll};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc::{self, error::TrySendError};

use crate::core::body::{Body, BoxError};

/// Byte conservati per direzione: oltre questo limite il body è "troncato" solo nella copia.
pub const BODY_LIMIT: usize = 256 * 1024;

// Event, RequestHead ed Exchange contengono token e cookie in chiaro:
// niente `Debug`, così non possono finire nei log per sbaglio.
pub enum Event {
    Started(RequestHead),
    /// Contiene tutto lo scambio: resta leggibile anche se `Started` è andato perso.
    Finished(Box<Exchange>),
}

#[derive(Clone)]
pub struct RequestHead {
    pub id: u64,
    pub started_at: SystemTime,
    pub client: SocketAddr,
    pub method: Method,
    pub uri: Uri,
    /// Header come inviati dal client, prima delle modifiche del proxy.
    pub headers: HeaderMap,
}

pub struct Exchange {
    pub request: RequestHead,
    pub request_body: CapturedBody,
    /// `None` se il client se n'è andato prima della risposta.
    pub status: Option<StatusCode>,
    pub response_headers: HeaderMap,
    pub response_body: CapturedBody,
    pub time_to_response: Option<Duration>,
    pub duration: Duration,
    pub outcome: Outcome,
}

#[derive(Default)]
pub struct CapturedBody {
    pub bytes: Vec<u8>,
    /// Byte realmente transitati.
    pub total: u64,
}

impl CapturedBody {
    pub fn truncated(&self) -> bool {
        self.total > self.bytes.len() as u64
    }

    fn push(&mut self, data: &[u8]) {
        self.total += data.len() as u64;
        let room = BODY_LIMIT - self.bytes.len();
        self.bytes.extend_from_slice(&data[..data.len().min(room)]);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Completed,
    /// Il client ha chiuso la connessione prima della fine.
    Interrupted,
    Failed(String),
}

/// Lato proxy della cattura. Il traffico non aspetta mai chi legge gli eventi.
pub struct Capture {
    tx: mpsc::Sender<Event>,
    next_id: AtomicU64,
    dropped: Arc<AtomicU64>,
}

impl Capture {
    pub fn channel(capacity: usize) -> (Self, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel(capacity);
        (Self { tx, next_id: AtomicU64::new(1), dropped: Arc::default() }, rx)
    }

    /// Contatore degli eventi persi perché il canale era pieno.
    pub fn dropped(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.dropped)
    }

    /// `None` se nessuno ascolta più: in quel caso non si copia nulla.
    pub(crate) fn begin(&self, req: &Request<Body>, client: SocketAddr) -> Option<Arc<Recording>> {
        if self.tx.is_closed() {
            return None;
        }
        let request = RequestHead {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            started_at: SystemTime::now(),
            client,
            method: req.method().clone(),
            uri: req.uri().clone(),
            headers: req.headers().clone(),
        };
        emit(&self.tx, &self.dropped, Event::Started(request.clone()));
        Some(Arc::new(Recording {
            started: Instant::now(),
            outcome: OnceLock::new(),
            exchange: Mutex::new(Some(Exchange {
                request,
                request_body: CapturedBody::default(),
                status: None,
                response_headers: HeaderMap::new(),
                response_body: CapturedBody::default(),
                time_to_response: None,
                duration: Duration::ZERO,
                outcome: Outcome::Interrupted,
            })),
            tx: self.tx.clone(),
            dropped: Arc::clone(&self.dropped),
        }))
    }
}

fn emit(tx: &mpsc::Sender<Event>, dropped: &AtomicU64, event: Event) {
    if let Err(TrySendError::Full(_)) = tx.try_send(event) {
        dropped.fetch_add(1, Ordering::Relaxed);
    }
}

/// Scambio in corso, condiviso dai due body. `Finished` parte quando cade l'ultimo
/// riferimento: così si registra anche una richiesta annullata a metà.
pub(crate) struct Recording {
    started: Instant,
    /// Vale il primo esito registrato; se manca, il client se n'è andato.
    outcome: OnceLock<Outcome>,
    exchange: Mutex<Option<Exchange>>,
    tx: mpsc::Sender<Event>,
    dropped: Arc<AtomicU64>,
}

impl Recording {
    pub(crate) fn request_body(self: &Arc<Self>, body: Body) -> Body {
        self.wrap(body, Side::Request)
    }

    pub(crate) fn response(self: &Arc<Self>, res: Response<Body>) -> Response<Body> {
        self.update(|ex| {
            ex.status = Some(res.status());
            ex.response_headers = res.headers().clone();
            ex.time_to_response = Some(self.started.elapsed());
        });
        res.map(|body| self.wrap(body, Side::Response))
    }

    pub(crate) fn fail(&self, reason: String) {
        self.settle(Outcome::Failed(reason));
    }

    fn settle(&self, outcome: Outcome) {
        let _ = self.outcome.set(outcome);
    }

    fn update(&self, change: impl FnOnce(&mut Exchange)) {
        if let Some(exchange) = self.exchange.lock().unwrap().as_mut() {
            change(exchange);
        }
    }

    fn wrap(self: &Arc<Self>, inner: Body, side: Side) -> Body {
        CaptureBody { inner, side, ended: false, recording: Arc::clone(self) }.boxed()
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let exchange = self.exchange.get_mut().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(mut exchange) = exchange {
            exchange.duration = self.started.elapsed();
            if let Some(outcome) = self.outcome.take() {
                exchange.outcome = outcome;
            }
            emit(&self.tx, &self.dropped, Event::Finished(Box::new(exchange)));
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Request,
    Response,
}

/// Lascia passare il body inalterato e ne copia l'inizio.
struct CaptureBody {
    inner: Body,
    side: Side,
    ended: bool,
    recording: Arc<Recording>,
}

impl HttpBody for CaptureBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = &mut *self;
        let polled = ready!(Pin::new(&mut this.inner).poll_frame(cx));
        match (&polled, this.side) {
            (Some(Ok(frame)), side) => {
                if let Some(data) = frame.data_ref() {
                    this.recording.update(|ex| match side {
                        Side::Request => ex.request_body.push(data),
                        Side::Response => ex.response_body.push(data),
                    });
                }
            }
            // Un upload che si spezza è colpa del client, non del backend.
            (Some(Err(_)), Side::Request) => this.recording.settle(Outcome::Interrupted),
            (Some(Err(e)), Side::Response) => this.recording.fail(e.to_string()),
            (None, _) => this.ended = true,
        }
        Poll::Ready(polled)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for CaptureBody {
    fn drop(&mut self) {
        // hyper non interroga più un body di cui conosce già la fine: `None` può non arrivare.
        if self.side == Side::Response && (self.ended || self.inner.is_end_stream()) {
            self.recording.settle(Outcome::Completed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::body::full;

    const CLIENT: &str = "10.1.2.3:5555";

    fn req() -> Request<Body> {
        Request::post("/x?a=1").body(full("ping")).unwrap()
    }

    async fn finished(rx: &mut mpsc::Receiver<Event>) -> Exchange {
        loop {
            if let Event::Finished(exchange) = rx.recv().await.unwrap() {
                return *exchange;
            }
        }
    }

    #[tokio::test]
    async fn records_a_complete_exchange() {
        let (capture, mut rx) = Capture::channel(8);
        let req = req();
        let rec = capture.begin(&req, CLIENT.parse().unwrap()).unwrap();
        let sent = rec.request_body(req.into_body()).collect().await.unwrap().to_bytes();
        let res = rec.response(Response::new(full("pong")));
        drop(rec);
        assert_eq!(res.body().size_hint().exact(), Some(4));
        let got = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!((&sent[..], &got[..]), (&b"ping"[..], &b"pong"[..]));

        assert!(matches!(rx.recv().await, Some(Event::Started(head)) if head.uri == "/x?a=1"));
        let ex = finished(&mut rx).await;
        assert_eq!((ex.request_body.bytes, ex.response_body.bytes), (b"ping".to_vec(), b"pong".to_vec()));
        assert_eq!((ex.status, ex.outcome), (Some(StatusCode::OK), Outcome::Completed));
    }

    #[tokio::test]
    async fn long_bodies_are_truncated_only_in_the_copy() {
        let (capture, mut rx) = Capture::channel(8);
        let rec = capture.begin(&req(), CLIENT.parse().unwrap()).unwrap();
        let res = rec.response(Response::new(full(vec![7u8; BODY_LIMIT + 1])));
        drop(rec);
        assert_eq!(res.into_body().collect().await.unwrap().to_bytes().len(), BODY_LIMIT + 1);
        let body = finished(&mut rx).await.response_body;
        assert_eq!((body.bytes.len(), body.total, body.truncated()), (BODY_LIMIT, BODY_LIMIT as u64 + 1, true));
    }

    #[tokio::test]
    async fn unread_response_is_interrupted_and_failure_wins() {
        let (capture, mut rx) = Capture::channel(8);
        let rec = capture.begin(&req(), CLIENT.parse().unwrap()).unwrap();
        drop(rec.response(Response::new(full("pong"))));
        drop(rec);
        assert_eq!(finished(&mut rx).await.outcome, Outcome::Interrupted);

        let rec = capture.begin(&req(), CLIENT.parse().unwrap()).unwrap();
        rec.fail("giù".into());
        let _ = rec.response(Response::new(full("x"))).into_body().collect().await;
        drop(rec);
        assert_eq!(finished(&mut rx).await.outcome, Outcome::Failed("giù".into()));
    }

    #[tokio::test]
    async fn full_channel_counts_losses_and_closed_channel_stops_copying() {
        let (capture, rx) = Capture::channel(1);
        for _ in 0..3 {
            drop(capture.begin(&req(), CLIENT.parse().unwrap()));
        }
        assert_eq!(capture.dropped().load(Ordering::Relaxed), 5, "6 eventi, 1 posto");
        drop(rx);
        assert!(capture.begin(&req(), CLIENT.parse().unwrap()).is_none());
    }
}
```

### 2. In `src/core/mod.rs` aggiungi

```rust
pub mod capture;
```

**Controllo:** 4 test verdi (gli avvisi "never used" spariscono nella parte B).

```powershell
cargo test capture
```

## Parte B: motore e cattura sul traffico

Compila solo dopo l'ultimo punto.

### 3. Modifiche a `src/core/proxy.rs`

**Import, sotto `use crate::core::body::...`.** Cerca:

```rust
use crate::core::body::{Body, IdleTimeoutBody, LastActivity};
```

e sostituisci con:

```rust
use crate::core::body::{Body, IdleTimeoutBody, LastActivity};
use crate::core::capture::Capture;
```

**Campo del plugin, in `struct ProxyHandler`.** Cerca:

```rust
    wasm_runtime: Arc<WasmRuntime>,
```

e sostituisci con:

```rust
    wasm_runtime: Option<Arc<WasmRuntime>>,
```

**Nuovo campo, nella stessa struct.** Cerca:

```rust
    middlewares: Vec<Arc<dyn Middleware>>,
```

e sostituisci con:

```rust
    middlewares: Vec<Arc<dyn Middleware>>,
    pub(crate) capture: Option<Capture>,
```

**Firma di `new`.** Cerca:

```rust
new(runtime: Arc<WasmRuntime>,
```

e sostituisci con:

```rust
new(runtime: Option<Arc<WasmRuntime>>,
```

**Dentro `new`.** Cerca:

```rust
            middlewares: Vec::new(),
```

e sostituisci con:

```rust
            middlewares: Vec::new(),
            capture: None,
```

**Nuovo metodo, prima di `forward`.** Cerca:

```rust
    pub async fn forward(
```

e sostituisci con:

```rust
    pub fn with_capture(mut self, capture: Capture) -> Self {
        self.capture = Some(capture);
        self
    }

    pub async fn forward(
```

**Plugin facoltativo, dentro `forward`.** Cerca:

```rust
        let ua_bytes = headers.get(USER_AGENT)
            .map(|v| v.as_bytes().to_vec())
            .unwrap_or_else(|| b"no-agent".to_vec());
        let wasm_runtime = Arc::clone(&self.wasm_runtime);
        let transformed = tokio::task::spawn_blocking(move || wasm_runtime.execute_plugin(&ua_bytes))
            .await
            .map_err(|_| AetherError::PluginFailure)?
            .map_err(|e| AetherError::WasmRuntime(format!("{e:#}")))?;

        match HeaderValue::from_bytes(&transformed) {
            Ok(v) => { req.headers_mut().insert(PLUGIN_HEADER, v); }
            Err(_) => tracing::warn!("Output del plugin non valido come header, ignorato"),
        }
```

e sostituisci con:

```rust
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
```

**Test: helper `handler`.** Cerca:

```rust
ProxyHandler::new(Arc::new(runtime_from_wat(name, plugin)), config)
```

e sostituisci con:

```rust
ProxyHandler::new(Some(Arc::new(runtime_from_wat(name, plugin))), config)
```

**Test: import.** Cerca:

```rust
    use crate::core::body::full;
```

e sostituisci con:

```rust
    use crate::core::body::full;
    use crate::core::capture::{Event, Exchange, Outcome};
```

**Test: altri import.** Cerca:

```rust
    use tokio::net::{TcpListener, TcpStream};
```

e sostituisci con:

```rust
    use std::sync::atomic::Ordering;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc::Receiver;
```

**Test nuovi.** Incolla in fondo al file, dentro `mod tests` (prima dell'ultima `}`):

```rust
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
    async fn bodyless_responses_are_completed() {
        let cases = [
            ("head", "HEAD", "HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\n", 200),
            ("not_modified", "GET", "HTTP/1.1 304 Not Modified\r\n\r\n", 304),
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
        assert!(matches!(ex.outcome, Outcome::Failed(reason) if !reason.is_empty()));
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
```

### 4. Modifiche a `src/core/server.rs`

**Dentro `respond`: sostituisci tutto il corpo della funzione.** Cerca:

```rust
    let req = req.map(|body| body.map_err(Into::into).boxed());
    Ok(handler.forward(req, client_addr).await.unwrap_or_else(|e| {
        // Il dettaglio resta nei log: al client solo lo status, per non esporre interni.
        error!("Proxy Error: {e:?}");
        let status = e.status();
        let mut res = Response::new(full(status.canonical_reason().unwrap_or("Gateway Error")));
        *res.status_mut() = status;
        res
    }))
```

e sostituisci con:

```rust
    let mut req = req.map(|body| body.map_err(Into::into).boxed());
    let recording = handler.capture.as_ref().and_then(|c| c.begin(&req, client_addr));
    if let Some(rec) = &recording {
        req = req.map(|body| rec.request_body(body));
    }

    let res = handler.forward(req, client_addr).await.unwrap_or_else(|e| {
        // Il dettaglio resta nei log: al client solo lo status, per non esporre interni.
        error!("Proxy Error: {e:?}");
        if let Some(rec) = &recording {
            rec.fail(e.to_string());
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
```

### 5. Modifiche a `src/config/mod.rs`

**Rendi `validate` visibile a `engine.rs`.** Cerca:

```rust
    fn validate(
```

e sostituisci con:

```rust
    pub(crate) fn validate(
```

### 6. Nuovo file `src/engine.rs`

```rust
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

/// Un proxy in esecuzione. Se viene abbandonato senza `stop` si spegne comunque,
/// perché il canale di arresto si chiude.
pub struct Engine {
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Engine {
    pub async fn start(config: AppConfig, wasm: Option<PathBuf>, capture: Option<Capture>) -> anyhow::Result<Self> {
        config.validate()?;
        let addr: SocketAddr = config.listen_addr.parse()
            .context("Indirizzo di ascolto non valido nel config")?;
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
        let task = tokio::spawn(serve(listener, Arc::new(handler), async {
            let _ = stopped.await;
        }));
        Ok(Self { addr, stop, task })
    }

    /// Indirizzo effettivo: utile quando la porta configurata è 0.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Ritorna quando la porta è libera e le connessioni sono terminate.
    pub async fn stop(self) {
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
}
```

### 7. Nuovo file `src/lib.rs`

```rust
pub mod config;
pub mod core;
pub mod engine;
pub mod error;
pub mod middleware;
pub mod wasm;
```

### 8. `src/main.rs`: sostituisci tutto il file

Le righe con `///` sopra gli argomenti sono il testo di `--help`: lasciale con tre barre.

```rust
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
```

**Controllo finale:** 34 test verdi e nessun avviso.

```powershell
cargo test
```

```powershell
cargo clippy --all-targets -- -D warnings
```

Nel `README.md` ricorda che `--wasm` è ora facoltativo.
