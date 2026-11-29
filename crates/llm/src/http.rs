//! The transport both dialects share: one pooled client, typed errors, and a body read under cancellation.

use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::{RequestBuilder, Response};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::sse;
use crate::{ErrorKind, Event, ProviderError, STREAM_CAPACITY, StopReason, Usage};

/// One dialect's reading of a response's events.
pub(crate) trait Decode: Send + 'static {
    /// Handles one event, appending the model events it completes. Returns why the reply ended, once it has.
    fn event(&mut self, data: &str, out: &mut Vec<Event>) -> Option<StopReason>;
    /// Handles a body that ended before the dialect's last event: the reply's end, if it had one.
    fn end(&mut self, _: &mut Vec<Event>) -> Option<StopReason> {
        None
    }
    /// The usage read and not yet sent, taken: what a reply cut short still cost.
    fn held(&mut self) -> Option<Usage>;
}

/// The process's HTTP client: rustls on ring, HTTP/2 where the server offers it, and idle connections kept
/// alive with pings for ten minutes, so a turn does not pay for a handshake.
pub(crate) fn client() -> Result<&'static reqwest::Client, StopReason> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            // reqwest takes rustls's process-wide provider; installing fails only when one is already set.
            let _ = rustls::crypto::ring::default_provider().install_default();
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(120))
                .pool_idle_timeout(Duration::from_secs(600))
                .http2_keep_alive_interval(Duration::from_secs(30))
                .http2_keep_alive_while_idle(true)
                .build()
                .map_err(|e| chain(&e))
        })
        .as_ref()
        .map_err(|e| error(false, format!("HTTP client: {e}")))
}

/// Sends the request and decodes its stream on a task of its own. The receiver ends with one `Event::Stop`.
pub(crate) fn spawn(
    request: RequestBuilder,
    decode: impl Decode,
    cancel: CancellationToken,
) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(STREAM_CAPACITY);
    tokio::spawn(async move {
        let reason = read(request, decode, &tx, &cancel).await;
        let _ = tx.send(Event::Stop { reason }).await;
    });
    rx
}

/// Sends a request answered by one JSON body, and reports the usage `count` reads from it.
pub(crate) fn spawn_once(
    request: RequestBuilder,
    count: fn(&Value) -> Option<Usage>,
    cancel: CancellationToken,
) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        let reason = tokio::select! {
            biased;
            () = cancel.cancelled() => StopReason::Cancelled,
            reason = once(request, count, &tx) => reason,
        };
        let _ = tx.send(Event::Stop { reason }).await;
    });
    rx
}

async fn once(
    request: RequestBuilder,
    count: fn(&Value) -> Option<Usage>,
    tx: &mpsc::Sender<Event>,
) -> StopReason {
    let response = match request.send().await {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => return refused(response).await,
        Err(e) => return failed(&e),
    };
    let reply = match response.bytes().await {
        Ok(body) => serde_json::from_slice::<Value>(&body).unwrap_or_default(),
        Err(e) => return failed(&e),
    };
    if let Some(usage) = count(&reply) {
        let _ = tx.send(Event::Usage(usage)).await;
    }
    StopReason::End
}

/// A stream holding only its stop, for a call that ends before it starts.
pub(crate) fn stopped(reason: StopReason) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(1);
    tx.try_send(Event::Stop { reason })
        .expect("a new channel has room for one event");
    rx
}

async fn read(
    request: RequestBuilder,
    mut decode: impl Decode,
    tx: &mpsc::Sender<Event>,
    cancel: &CancellationToken,
) -> StopReason {
    let response = tokio::select! {
        biased;
        () = cancel.cancelled() => return StopReason::Cancelled,
        response = request.send() => response,
    };
    let mut response = match response {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            return tokio::select! {
                biased;
                () = cancel.cancelled() => StopReason::Cancelled,
                reason = refused(response) => reason,
            };
        }
        Err(e) => return failed(&e),
    };
    let (mut sse, mut out) = (sse::Decoder::default(), Vec::new());
    let cut = || error(true, "the stream ended before the reply did".into());
    let reason = 'read: loop {
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => break StopReason::Cancelled,
            chunk = response.chunk() => chunk,
        };
        let chunk = match chunk {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break decode.end(&mut out).unwrap_or_else(cut),
            Err(e) => break failed(&e),
        };
        for event in sse.feed(&chunk) {
            let stop = decode.event(&event, &mut out);
            if !forward(tx, &mut out).await {
                break 'read StopReason::Cancelled;
            }
            if let Some(reason) = stop {
                break 'read reason;
            }
        }
    };
    // A reply cut short, by a cancel or a broken stream, is still counted for what it cost so far.
    out.extend(decode.held().map(Event::Usage));
    forward(tx, &mut out).await;
    reason
}

/// Sends what was decoded. False when nobody is listening any more.
async fn forward(tx: &mpsc::Sender<Event>, out: &mut Vec<Event>) -> bool {
    for event in out.drain(..) {
        if tx.send(event).await.is_err() {
            return false;
        }
    }
    true
}

/// An error status: retryable when the provider is busy or failing, an overflow when the request is too
/// large for the model, fatal when it is otherwise at fault.
async fn refused(response: Response) -> StopReason {
    let status = response.status().as_u16();
    let after_ms = retry_after(response.headers());
    let body = response.text().await.unwrap_or_default();
    let kind = match status {
        408 | 429 | 500..=599 => ErrorKind::Retryable { after_ms },
        413 => ErrorKind::Overflow,
        400 if overflows(&body) => ErrorKind::Overflow,
        _ => ErrorKind::Fatal,
    };
    let message = format!("HTTP {status}: {}", excerpt(&said(&body).unwrap_or(body)));
    StopReason::Error(ProviderError { kind, message })
}

/// Whether a refusal says the request outgrew the model's window, in the words providers use for it.
fn overflows(body: &str) -> bool {
    const SAID: &str = "prompt is too long|prompt too long|input is too long|context window|context length|\
                        context size|maximum number of tokens|maximum prompt length|reduce the length|\
                        input length|model token limit";
    let body = body.to_lowercase().replace('_', " ");
    SAID.split('|').any(|said| body.contains(said))
}

/// The provider's own words in an error body, wherever its dialect or server puts them.
fn said(body: &str) -> Option<String> {
    let body: Value = serde_json::from_str(body).ok()?;
    // Gemini's OpenAI endpoint sends a list of one.
    let one = body.get(0).unwrap_or(&body);
    let words = [&one["error"]["message"], &one["error"], &one["message"]];
    words.into_iter().find_map(Value::as_str).map(str::to_owned)
}

/// `retry-after-ms`, or `retry-after` in seconds. An HTTP date is ignored, and the backoff applies.
fn retry_after(headers: &HeaderMap) -> Option<u64> {
    let number = |name| headers.get(name)?.to_str().ok()?.trim().parse::<f64>().ok();
    let ms = number("retry-after-ms").or_else(|| number("retry-after").map(|s| s * 1000.0))?;
    Some(ms as u64)
}

/// A transport failure: a request that cannot be built is fatal; anything on the wire may pass.
fn failed(e: &reqwest::Error) -> StopReason {
    error(!e.is_builder(), chain(e))
}

/// An error and its causes, on one line.
fn chain(error: &dyn std::error::Error) -> String {
    let causes = std::iter::successors(error.source(), |&cause| cause.source());
    causes.fold(error.to_string(), |line, cause| format!("{line}: {cause}"))
}

/// A streamed `what`, a chunk or an event, as JSON; one that does not parse ends the stream with its excerpt.
pub(crate) fn parse(data: &str, what: &str) -> Result<Value, StopReason> {
    serde_json::from_str(data)
        .map_err(|e| error(false, format!("unreadable {what} ({e}): {}", excerpt(data))))
}

/// At most 500 characters of `text`, on one line.
fn excerpt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(500) {
        Some((cut, _)) => format!("{}…", &flat[..cut]),
        None => flat,
    }
}

/// A call's streamed arguments: none is an empty object, and a cut call keeps its raw text.
pub(crate) fn args(json: String) -> Value {
    match json.trim() {
        "" => json!({}),
        _ => serde_json::from_str(&json).unwrap_or(Value::String(json)),
    }
}

/// A failed call's stop: worth trying again or not, and why.
pub(crate) fn error(retry: bool, message: String) -> StopReason {
    let kind = if retry {
        ErrorKind::Retryable { after_ms: None }
    } else {
        ErrorKind::Fatal
    };
    StopReason::Error(ProviderError { kind, message })
}
