use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body as HttpBody, Bytes, Frame, SizeHint};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::time::{sleep, Instant, Sleep};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = BoxBody<Bytes, BoxError>;

pub fn full(data: impl Into<Bytes>) -> Body {
    Full::new(data.into()).map_err(|never| match never {}).boxed()
}

/// Istante dell'ultimo frame transitato, condiviso con chi attende la risposta.
pub type LastActivity = Arc<Mutex<Instant>>;

/// Body in streaming che fallisce se per `idle` non arriva alcun dato. Il limite è
/// sull'inattività, non sulla durata: un trasferimento lungo ma vivo non viene interrotto.
pub struct IdleTimeoutBody {
    inner: Body,
    idle: Duration,
    /// Attivo solo mentre si aspettano dati: un client lento a leggere non conta come inattività.
    timer: Option<Pin<Box<Sleep>>>,
    last_activity: LastActivity,
}

impl IdleTimeoutBody {
    pub fn new(inner: Body, idle: Duration, last_activity: LastActivity) -> Self {
        Self { inner, idle, timer: None, last_activity }
    }
}

impl HttpBody for IdleTimeoutBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = &mut *self;
        if let Poll::Ready(frame) = Pin::new(&mut this.inner).poll_frame(cx) {
            this.timer = None;
            *this.last_activity.lock().unwrap() = Instant::now();
            return Poll::Ready(frame);
        }
        let idle = this.idle;
        let timer = this.timer.get_or_insert_with(|| Box::pin(sleep(idle)));
        match timer.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Some(Err("nessun dato ricevuto entro il timeout di inattività".into()))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
