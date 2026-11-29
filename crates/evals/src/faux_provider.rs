//! A provider that replays scripted replies and records what it was asked.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use llm::{
    ErrorKind, Event, Provider, ProviderError, Request, STREAM_CAPACITY, StopReason, ToolCall,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// The events of one call, replayed as scripted. Nothing is added, so a script can also play a broken stream.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    /// Events to emit, in order. A well-formed reply ends with one `stop`.
    pub events: Vec<Event>,
    /// Pause before each event, in milliseconds.
    #[serde(default)]
    pub delay_ms: u64,
    /// After the events, wait for cancellation, then stop with `cancelled`.
    #[serde(default)]
    pub hang: bool,
}

impl Reply {
    /// A text answer that ends the turn.
    pub fn text(text: &str) -> Self {
        Reply {
            events: vec![
                Event::TextDelta {
                    text: text.to_owned(),
                },
                stop(StopReason::End),
            ],
            ..Reply::default()
        }
    }

    /// One tool call.
    pub fn tool(id: &str, name: &str, args: serde_json::Value) -> Self {
        let call = ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            args,
            signature: None,
        };
        Reply {
            events: vec![Event::ToolCall(call), stop(StopReason::ToolUse)],
            ..Reply::default()
        }
    }
}

/// Serves one scripted `Reply` per call, in order. Calls beyond the script get a fatal error. A warming
/// call (`max_tokens: 0`) ends at once and takes no reply, as a provider's would.
pub struct FauxProvider {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<Request>>,
    warms: Mutex<Vec<Request>>,
}

impl FauxProvider {
    /// A provider that will serve these replies.
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        FauxProvider {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
            warms: Mutex::new(Vec::new()),
        }
    }

    /// How many warming calls it got.
    pub fn warms(&self) -> usize {
        self.warmed().len()
    }

    /// Every warming call received so far, in order.
    pub fn warmed(&self) -> Vec<Request> {
        self.warms
            .lock()
            .expect("no test panics while holding the lock")
            .clone()
    }

    /// Every request received so far, in order, warming calls aside.
    pub fn requests(&self) -> Vec<Request> {
        self.requests
            .lock()
            .expect("no test panics while holding the lock")
            .clone()
    }
}

impl Provider for FauxProvider {
    fn stream(&self, request: Request, cancel: CancellationToken) -> mpsc::Receiver<Event> {
        let (tx, rx) = mpsc::channel(STREAM_CAPACITY);
        if request.max_tokens == 0 {
            self.warms
                .lock()
                .expect("no test panics while holding the lock")
                .push(request);
            tx.try_send(stop(StopReason::End))
                .expect("a new channel has room");
            return rx;
        }
        self.requests
            .lock()
            .expect("no test panics while holding the lock")
            .push(request);
        let reply = self
            .replies
            .lock()
            .expect("no test panics while holding the lock")
            .pop_front();
        tokio::spawn(play(reply, tx, cancel));
        rx
    }
}

async fn play(reply: Option<Reply>, tx: mpsc::Sender<Event>, cancel: CancellationToken) {
    let Some(reply) = reply else {
        let error = ProviderError {
            kind: ErrorKind::Fatal,
            message: "faux provider: no scripted reply left".to_owned(),
        };
        let _ = tx.send(stop(StopReason::Error(error))).await;
        return;
    };
    for event in reply.events {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = tx.send(stop(StopReason::Cancelled)).await;
                return;
            }
            () = tokio::time::sleep(Duration::from_millis(reply.delay_ms)) => {}
        }
        if tx.send(event).await.is_err() {
            return;
        }
    }
    if reply.hang {
        cancel.cancelled().await;
        let _ = tx.send(stop(StopReason::Cancelled)).await;
    }
}

fn stop(reason: StopReason) -> Event {
    Event::Stop { reason }
}
