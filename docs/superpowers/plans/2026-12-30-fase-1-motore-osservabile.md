# Fase 1: motore osservabile. Piano di implementazione

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** trasformare Aether in una libreria che si avvia e si ferma a comando e che, se richiesto, emette una copia del traffico, senza cambiare la CLI.

**Architecture:** `main.rs` diventa un client di `lib.rs`. `Engine` possiede listener e arresto. La cattura avvolge i body in `respond` (`src/core/server.rs`), all'esterno di `ProxyHandler::forward`: così registra anche gli errori generati dal proxy e, quando è spenta, non aggiunge alcun wrapper.

**Tech Stack:** Rust 2021, tokio, hyper 1, wasmtime 36. Nessuna dipendenza nuova.

**Spec:** `docs/PIANO-GUI.md`

## Global Constraints

- `aether-proxy --config … --wasm …` continua a funzionare, con i `config.yaml` e i plugin di oggi.
- `cargo build` non compila nessuna dipendenza grafica.
- Senza GUI collegata, il proxy non copia né conserva alcun body.
- Il traffico non aspetta mai la GUI: solo `try_send`, mai `send().await`.
- Copia fino a 256 KB (`256 * 1024` byte) per direzione, poi "troncato".
- `Exchange`, `RequestHead` ed `Event` contengono segreti in chiaro: niente `Debug`, niente log. L'oscuramento è della fase 2.
- Commenti e messaggi in italiano, come nel codice esistente.
- Lavorare sul branch `fase-1-motore`, non su `main`.
- Test in moduli `#[cfg(test)]` dentro `src/`: da `tests/` lo spegnimento durerebbe 10 s invece di 300 ms.
- Da Git Bash, se il linker fallisce: `export PATH=/c/msys64/mingw64/bin:$PATH`.

## Review Focus

1. Il client si disconnette prima che il backend risponda: scambio `Interrupted` senza stato, non una riga persa (Task 4).
2. Risposte senza body (HEAD, 304): `Completed`, non "interrotte" (Task 4).
3. Backend spento: lo scambio mostra il 502 e il motivo (Task 4).
4. Porta occupata: errore che nomina l'indirizzo, e il motore già attivo continua a rispondere (Task 2).
5. La GUI smette di ascoltare: il traffico continua e i body non vengono più copiati (Task 3).

## File

| File | Ruolo |
|---|---|
| `src/lib.rs` (nuovo) | espone i moduli |
| `src/engine.rs` (nuovo) | avvio e arresto |
| `src/core/capture.rs` (nuovo) | eventi, copia limitata, esito |
| `src/main.rs` | solo argomenti, log e ctrl-c |
| `src/core/proxy.rs` | plugin facoltativo, campo `capture` |
| `src/core/server.rs` | collega la cattura in `respond` |

---

### Task 1: Libreria e plugin facoltativo

**Files:** Create `src/lib.rs`; Modify `src/main.rs`, `src/core/proxy.rs`, `README.md`

**Interfaces:**
- Produces: crate `aether_proxy` con `pub mod config, core, error, middleware, wasm`; `ProxyHandler::new(runtime: Option<Arc<WasmRuntime>>, config: AppConfig) -> anyhow::Result<Self>`.

- [ ] **Step 1: Test che fallisce** in `src/core/proxy.rs`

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
```

- [ ] **Step 2:** `cargo test works_without_plugin`. Atteso: errore di compilazione, tipo `Option` inatteso.
- [ ] **Step 3: Implementare.** I `mod` passano da `main.rs` a `lib.rs` come `pub mod`; `main.rs` importa da `aether_proxy::`. In `forward`, senza runtime si salta l'intero blocco WASM. `--wasm` diventa `Option<String>`. L'helper di test `handler(...)` passa `Some(...)`.
- [ ] **Step 4: README.** `--wasm` è facoltativo; senza plugin l'header `X-Wasm-Processed` non viene aggiunto.
- [ ] **Step 5:** `cargo test` e `cargo clippy --all-targets -- -D warnings`. Atteso: tutto verde.
- [ ] **Step 6:** `git commit -am "refactor: motore come libreria e plugin facoltativo"` (dopo `git add src/lib.rs`).

### Task 2: Avvio e arresto ripetibili

**Files:** Create `src/engine.rs`; Modify `src/lib.rs`, `src/main.rs`, `src/config/mod.rs`

**Interfaces:**
- Consumes: `ProxyHandler::new` del Task 1; `serve(listener, handler, shutdown)` esistente.
- Produces:

```rust
pub struct Engine { /* indirizzo, oneshot di arresto, JoinHandle di serve */ }
impl Engine {
    pub async fn start(config: AppConfig, wasm: Option<PathBuf>) -> anyhow::Result<Engine>;
    pub fn local_addr(&self) -> SocketAddr;
    pub async fn stop(self); // ritorna a listener chiuso e connessioni terminate
}
```

- [ ] **Step 1: Test che falliscono** in `src/engine.rs`. Helper `config(addr: &str) -> AppConfig` con `target_url: "http://127.0.0.1:1"`; helper `status(addr: SocketAddr) -> String` che invia `GET / HTTP/1.1` con `Connection: close` e ritorna la prima riga.

```rust
#[tokio::test]
async fn restarts_on_the_same_port() {
    let mut addr = "127.0.0.1:0".to_string();
    for _ in 0..3 {
        let engine = Engine::start(config(&addr), None).await.unwrap();
        addr = engine.local_addr().to_string();
        assert!(status(engine.local_addr()).await.contains("502"));
        engine.stop().await;
        assert!(TcpStream::connect(&addr).await.is_err());
    }
}

#[tokio::test]
async fn busy_port_is_a_clear_error() {
    let first = Engine::start(config("127.0.0.1:0"), None).await.unwrap();
    let addr = first.local_addr();
    let err = Engine::start(config(&addr.to_string()), None).await.err().unwrap();
    assert!(format!("{err:#}").contains(&addr.to_string()));
    assert!(status(addr).await.contains("502"), "il primo motore resta attivo");
}

#[tokio::test]
async fn invalid_config_does_not_start() {
    let bad = AppConfig { target_url: "httpbin.org".into(), listen_addr: "127.0.0.1:0".into() };
    assert!(Engine::start(bad, None).await.is_err());
}
```

- [ ] **Step 2:** `cargo test engine::`. Atteso: errore di compilazione, `Engine` non esiste.
- [ ] **Step 3: Implementare.** `start` sposta qui la logica di `main.rs` (stessi messaggi di errore, `LoggerMiddleware` incluso) e chiama `AppConfig::validate`, che diventa `pub(crate)`. L'arresto usa `tokio::sync::oneshot`: anche un `Engine` abbandonato senza `stop` si spegne, perché il canale si chiude. `main.rs` fa `start`, attende ctrl-c, `stop`.
- [ ] **Step 4:** `cargo test` e clippy come nel Task 1. Atteso: tutto verde.
- [ ] **Step 5: Prova della CLI.** `cargo run -- --config config.yaml`, poi `curl -i http://127.0.0.1:8080/get`: 200 da httpbin (serve la rete). Ripetere con `--wasm plugin/target/wasm32-unknown-unknown/release/plugin.wasm`: nel JSON compare `X-Wasm-Processed`. Ctrl-c termina il processo.
- [ ] **Step 6:** `git add -A src && git commit -m "feat: avvio e arresto ripetibili del motore"`

### Task 3: Registrazione di uno scambio

**Files:** Create `src/core/capture.rs`; Modify `src/core/mod.rs`

**Interfaces:**
- Consumes: `Body`, `BoxError`, `full` da `src/core/body.rs`.
- Produces:

```rust
pub const BODY_LIMIT: usize = 256 * 1024;

pub enum Event { Started(RequestHead), Finished(Box<Exchange>) }

#[derive(Clone)]
pub struct RequestHead {
    pub id: u64, pub started_at: SystemTime, pub client: SocketAddr,
    pub method: Method, pub uri: Uri, pub headers: HeaderMap, // come inviati dal client
}
pub struct Exchange {
    pub request: RequestHead, pub request_body: CapturedBody,
    pub status: Option<StatusCode>, pub response_headers: HeaderMap, pub response_body: CapturedBody,
    pub time_to_response: Option<Duration>, pub duration: Duration, pub outcome: Outcome,
}
#[derive(Default)]
pub struct CapturedBody { pub bytes: Vec<u8>, pub total: u64 }
impl CapturedBody { pub fn truncated(&self) -> bool; } // total > bytes.len()
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome { Completed, Interrupted, Failed(String) }

pub struct Capture { /* Sender<Event>, contatore id, Arc<AtomicU64> persi */ }
impl Capture {
    pub fn channel(capacity: usize) -> (Capture, mpsc::Receiver<Event>);
    pub fn dropped(&self) -> Arc<AtomicU64>;
    /// `None` se il ricevitore è chiuso: nessuna copia. Altrimenti emette `Started`.
    pub(crate) fn begin(&self, req: &Request<Body>, client: SocketAddr) -> Option<Arc<Recording>>;
}
pub(crate) struct Recording { /* Mutex<Option<Exchange>>, Instant, Sender, persi */ }
impl Recording {
    pub(crate) fn request_body(self: &Arc<Self>, body: Body) -> Body;
    pub(crate) fn response(self: &Arc<Self>, res: Response<Body>) -> Response<Body>;
    pub(crate) fn fail(&self, reason: String);
}
```

**Regole:**
- `Finished` parte nel `Drop` di `Recording`, cioè quando risposta e upload sono entrambi finiti o abbandonati. Così copre anche una richiesta annullata a metà.
- L'esito iniziale è `Interrupted`. Diventa `Completed` se il body di risposta restituisce `None`, oppure se al suo `Drop` `inner.is_end_stream()` è vero: hyper non interroga più un body di cui conosce già la fine. Un errore del body lo rende `Failed`. `Failed` non viene mai sovrascritto.
- Il wrapper del body delega `poll_frame`, `is_end_stream` e `size_hint` senza alterarli; `size_hint` serve a conservare `Content-Length`.
- `Event` contiene già tutto in `Finished`: perdere `Started` non rende lo scambio illeggibile.
- `try_send` con canale pieno incrementa i persi; con canale chiuso non fa nulla.

- [ ] **Step 1: Test che falliscono** in `src/core/capture.rs`. Helper `finished(rx) -> Exchange` che scarta gli `Started`; `req()` crea `POST /x?a=1` con body `ping`.

```rust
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
    assert!(matches!(rx.recv().await, Some(Event::Started(h)) if h.uri == "/x?a=1"));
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
    for _ in 0..3 { drop(capture.begin(&req(), CLIENT.parse().unwrap())); }
    assert_eq!(capture.dropped().load(Ordering::Relaxed), 5); // 6 eventi, 1 posto
    drop(rx);
    assert!(capture.begin(&req(), CLIENT.parse().unwrap()).is_none());
}
```

- [ ] **Step 2:** `cargo test capture::`. Atteso: errore di compilazione, `Capture` non esiste.
- [ ] **Step 3: Implementare** secondo firme e regole. Un solo tipo privato `CaptureBody` con la direzione come campo.
- [ ] **Step 4:** `cargo test` e clippy. Atteso: verde. Se clippy segnala `begin`, `request_body`, `response` o `fail` come inutilizzati, unire questo commit a quello del Task 4 invece di aggiungere `allow`.
- [ ] **Step 5:** `git add -A src && git commit -m "feat: registrazione limitata degli scambi"`

### Task 4: Cattura nel traffico reale

**Files:** Modify `src/core/server.rs`, `src/core/proxy.rs`, `src/engine.rs`, `src/main.rs`

**Interfaces:**
- Consumes: `Capture`, `Recording` del Task 3; `Engine` del Task 2.
- Produces: `ProxyHandler::with_capture(self, capture: Capture) -> Self`, campo `pub(crate) capture: Option<Capture>`; `Engine::start(config: AppConfig, wasm: Option<PathBuf>, capture: Option<Capture>)`. La CLI passa `None`. La GUI userà `Capture::channel(256)`: con body da 256 KB per direzione, al massimo circa 128 MB in coda.

- [ ] **Step 1: Test che falliscono** nel modulo test di `src/core/proxy.rs`. Helper:
  - `captured(name, target) -> (SocketAddr, Receiver<Event>)`: proxy con `Capture::channel(64)`, plugin `ECHO` e `body_idle_timeout`/`upstream_timeout` a 30 s, così una disconnessione non si confonde con un timeout;
  - `finished(rx) -> Exchange`: come nel Task 3, con limite di 5 s;
  - `spawn_echo() -> SocketAddr`: server hyper http1 che risponde con `Response::new(req.into_body())`.

| Test | Azione | Asserzioni |
|---|---|---|
| `large_body_is_identical_with_capture` | POST di 10 MB (`i % 251`) verso `spawn_echo`, client `hyper_util` | byte ricevuti uguali agli inviati; `request_body.total` e `response_body.total` = 10 * 1024 * 1024; entrambi `truncated()`; `Completed` |
| `full_channel_never_blocks_traffic` | `Capture::channel(1)` mai letto, 20 GET in sequenza entro 5 s | tutte 200; `dropped` arriva a 39 |
| `client_leaving_mid_response_is_interrupted` | `GET /stall`, legge fino ad `abc`, chiude il socket | `Interrupted`, stato 200, body `abc` |
| `client_leaving_before_response_is_interrupted` | `GET /silent`, attende `Started`, chiude il socket | `Interrupted`, `status == None` |
| `bodyless_responses_are_completed` | `HEAD /` verso upstream che risponde 200 con `content-length: 5` senza body; `GET /` verso upstream che risponde 304 | `Completed` in entrambi i casi |
| `proxy_errors_are_recorded` | GET verso `http://127.0.0.1:1` | stato 502, `Failed(motivo)` con motivo non vuoto; al client arriva solo `Bad Gateway` |
| `stalled_backend_is_failed` | `/stall` con `body_idle_timeout` a 400 ms | `Failed`, body `abc` |

- [ ] **Step 2:** `cargo test proxy::`. Atteso: errore di compilazione, `with_capture` non esiste.
- [ ] **Step 3: Implementare.** In `respond`: `begin` prima di `forward`, `request_body` sul body in ingresso, `fail(e.to_string())` nel ramo d'errore, `response` sulla risposta finale. Con `begin` a `None` il percorso resta quello di oggi. Aggiornare le chiamate a `Engine::start`.
- [ ] **Step 4:** `cargo test` ripetuto 3 volte e clippy. Atteso: sempre verde.
- [ ] **Step 5: Dipendenze.** `git diff main -- Cargo.toml Cargo.lock` non mostra nulla.
- [ ] **Step 6:** `git add -A src && git commit -m "feat: cattura facoltativa del traffico"`

## Fine della fase

I quattro criteri di `docs/PIANO-GUI.md`: CLI invariata (Task 2, Step 5), body da 10 MB identico, canale pieno e scambio interrotto (Task 4).
