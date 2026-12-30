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
use crate::error::describe;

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
        let data = &data[..data.len().min(BODY_LIMIT - self.bytes.len())];
        let needed = self.bytes.len() + data.len();
        // Il raddoppio automatico di `Vec` potrebbe allocare quasi il doppio del limite.
        if needed > self.bytes.capacity() {
            let capacity = needed.max(self.bytes.capacity() * 2).min(BODY_LIMIT);
            self.bytes.reserve_exact(capacity - self.bytes.len());
        }
        self.bytes.extend_from_slice(data);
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
                // I trailer chiudono il body: dopo, hyper non chiede altro.
                this.ended |= frame.is_trailers();
            }
            // Un upload che si spezza è colpa del client, non del backend.
            (Some(Err(_)), Side::Request) => this.recording.settle(Outcome::Interrupted),
            (Some(Err(e)), Side::Response) => this.recording.fail(describe(&**e)),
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

    #[test]
    fn copy_never_allocates_more_than_the_limit() {
        let mut body = CapturedBody::default();
        for _ in 0..4 {
            body.push(&[0; 100_000]);
        }
        assert_eq!((body.bytes.len(), body.total), (BODY_LIMIT, 400_000));
        assert!(body.bytes.capacity() <= BODY_LIMIT, "{}", body.bytes.capacity());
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
