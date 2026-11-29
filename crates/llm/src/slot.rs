//! A model slot: the one retry layer. It retries its primary model, then tries its fallback.

use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{ErrorKind, Event, Provider, ProviderError, Request, STREAM_CAPACITY, StopReason};

/// Attempts per model before moving on.
const ATTEMPTS: u32 = 3;
/// The first backoff, doubled for each later attempt.
const BACKOFF_MS: u64 = 500;
/// A longer `retry-after` moves to the next model rather than holding the turn.
const MAX_WAIT_MS: u64 = 30_000;

/// A model on a provider.
#[derive(Clone)]
pub struct Target {
    /// The endpoint.
    pub provider: Arc<dyn Provider>,
    /// The model id sent with each request.
    pub model: String,
}

/// The models of one slot, tried in order.
#[derive(Clone)]
pub struct Slot {
    targets: Vec<Target>,
}

impl Slot {
    /// A slot that falls back to `fallback`, if there is one, once `primary` keeps failing.
    pub fn new(primary: Target, fallback: Option<Target>) -> Self {
        let targets = std::iter::once(primary).chain(fallback).collect();
        Slot { targets }
    }
}

impl Provider for Slot {
    /// Sets each attempt's model. Only failures before any text or call are retried: those cannot be
    /// taken back once streamed, while reasoning is thought again.
    fn stream(&self, request: Request, cancel: CancellationToken) -> mpsc::Receiver<Event> {
        let (tx, rx) = mpsc::channel(STREAM_CAPACITY);
        let targets = self.targets.clone();
        tokio::spawn(async move {
            let reason = run(&targets, request, &tx, &cancel).await;
            let _ = tx.send(Event::Stop { reason }).await;
        });
        rx
    }
}

async fn run(
    targets: &[Target],
    request: Request,
    tx: &mpsc::Sender<Event>,
    cancel: &CancellationToken,
) -> StopReason {
    let mut last: Option<ProviderError> = None;
    for target in targets {
        if let Some(error) = &last {
            let _ = retry(tx, &target.model, 0, &error.message).await;
        }
        for attempt in 1..=ATTEMPTS {
            let error = match pass(target, request.clone(), tx, cancel).await {
                Ok(reason) => return reason,
                Err(error) => last.insert(error),
            };
            let wait = match error.kind {
                ErrorKind::Retryable { after_ms } if attempt < ATTEMPTS => {
                    after_ms.unwrap_or_else(|| backoff(attempt))
                }
                _ => MAX_WAIT_MS + 1,
            };
            if wait > MAX_WAIT_MS {
                break;
            }
            if !retry(tx, &target.model, wait, &error.message).await {
                return StopReason::Cancelled;
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return StopReason::Cancelled,
                () = tokio::time::sleep(Duration::from_millis(wait)) => {}
            }
        }
    }
    StopReason::Error(last.expect("every target made at least one attempt"))
}

/// Forwards one attempt. Returns its error instead when it failed before any text or call.
async fn pass(
    target: &Target,
    mut request: Request,
    tx: &mpsc::Sender<Event>,
    cancel: &CancellationToken,
) -> Result<StopReason, ProviderError> {
    request.model.clone_from(&target.model);
    let mut events = target.provider.stream(request, cancel.clone());
    let mut started = false;
    while let Some(event) = events.recv().await {
        match event {
            Event::Stop {
                reason: StopReason::Error(error),
            } if !started => return Err(error),
            Event::Stop { reason } => return Ok(reason),
            event => {
                started |= matches!(event, Event::TextDelta { .. } | Event::ToolCall(_));
                if tx.send(event).await.is_err() {
                    return Ok(StopReason::Cancelled);
                }
            }
        }
    }
    let message = format!("{}: the stream closed without a stop", target.model);
    Ok(crate::http::error(false, message))
}

/// Announces the next attempt. False when nobody is listening any more.
async fn retry(tx: &mpsc::Sender<Event>, model: &str, after_ms: u64, error: &str) -> bool {
    let event = Event::Retry {
        model: model.into(),
        after_ms,
        error: error.into(),
    };
    tx.send(event).await.is_ok()
}

/// Exponential, with a quarter of jitter either way, so that clients that failed together retry apart.
fn backoff(attempt: u32) -> u64 {
    let base = BACKOFF_MS << (attempt - 1);
    let jitter = RandomState::new().hash_one(attempt) % (base / 2 + 1);
    base - base / 4 + jitter
}
