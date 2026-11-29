//! JSON-RPC 2.0 over newline-delimited JSON: our calls and their results, and the agent's own requests and
//! notifications, which arrive on one bounded channel in order.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// Messages the agent sends on its own that the client has not read yet.
const INCOMING: usize = 256;

/// A message the agent sent on its own.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// A request, answered with [`Rpc::reply`].
    Request {
        /// Its id, which the reply echoes.
        id: Value,
        /// The method.
        method: String,
        /// Its params.
        params: Value,
    },
    /// A notification.
    Notification {
        /// The method.
        method: String,
        /// Its params.
        params: Value,
    },
}

/// An error from the agent, or from the connection to it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RpcError {
    /// The JSON-RPC code; [`RpcError::GONE`] once the agent's output has closed.
    pub code: i64,
    /// What went wrong.
    pub message: String,
}

impl RpcError {
    /// The code for a connection the agent closed: in the range JSON-RPC leaves to implementations.
    pub const GONE: i64 = -32099;
    /// The code for a result this client cannot read.
    pub const MALFORMED: i64 = -32603;

    /// An error to send back, or one this client met.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        let message = message.into();
        RpcError { code, message }
    }

    fn gone() -> Self {
        RpcError::new(RpcError::GONE, "the agent closed its connection")
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for RpcError {}

/// The calls waiting for results; none once the agent's output has closed, when nothing would answer.
type Pending = Arc<Mutex<Option<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>>;

/// The client's end of a connection. Clones share it.
#[derive(Clone)]
pub struct Rpc {
    out: mpsc::Sender<String>,
    pending: Pending,
    next: Arc<AtomicU64>,
}

impl Rpc {
    /// Starts reading and writing. What the agent sends on its own arrives on the receiver, which closes, as
    /// every waiting call fails, when the agent's output does.
    pub fn start<R, W>(reader: R, writer: W) -> (Rpc, mpsc::Receiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, lines) = mpsc::channel(64);
        let (incoming, received) = mpsc::channel(INCOMING);
        let pending = Pending::new(Mutex::new(Some(HashMap::new())));
        tokio::spawn(write(writer, lines));
        tokio::spawn(read(reader, pending.clone(), incoming));
        let next = Arc::new(AtomicU64::new(1));
        (Rpc { out, pending, next }, received)
    }

    /// Calls a method and waits for its result.
    pub async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, RpcError> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let registered = lock(&self.pending).as_mut().map(|w| w.insert(id, tx));
        if registered.is_none() {
            return Err(RpcError::gone());
        }
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(error) = self.send(&request).await {
            lock(&self.pending).as_mut().map(|w| w.remove(&id));
            return Err(error);
        }
        let result = rx.await.unwrap_or_else(|_| Err(RpcError::gone()))?;
        serde_json::from_value(result)
            .map_err(|e| RpcError::new(RpcError::MALFORMED, format!("{method}: {e}")))
    }

    /// Sends a notification.
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), RpcError> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await
    }

    /// Answers one of the agent's requests.
    pub async fn reply(&self, id: Value, result: Result<Value, RpcError>) -> Result<(), RpcError> {
        let message = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        };
        self.send(&message).await
    }

    async fn send(&self, message: &Value) -> Result<(), RpcError> {
        let line = format!("{message}\n");
        self.out.send(line).await.map_err(|_| RpcError::gone())
    }
}

async fn write<W: AsyncWrite + Unpin>(mut writer: W, mut lines: mpsc::Receiver<String>) {
    while let Some(line) = lines.recv().await {
        if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
            return;
        }
    }
}

async fn read<R: AsyncRead + Unpin>(reader: R, pending: Pending, incoming: mpsc::Sender<Incoming>) {
    // Bytes until parsed, so a line that is not UTF-8 is skipped as any other junk is.
    let mut lines = BufReader::new(reader).split(b'\n');
    while let Ok(Some(line)) = lines.next_segment().await {
        match serde_json::from_slice(&line) {
            Ok(message) => sort(message, &pending, &incoming).await,
            Err(_) => eprintln!("acp: not JSON, ignored: {}", String::from_utf8_lossy(&line)),
        }
    }
    // A call whose waiter is dropped fails with GONE, and so does any call made after.
    lock(&pending).take();
}

/// A result goes to the call waiting for it; anything else goes to the client.
async fn sort(mut message: Value, pending: &Pending, incoming: &mpsc::Sender<Incoming>) {
    let id = message.get_mut("id").map(Value::take);
    let method = message["method"].as_str().map(str::to_owned);
    let params = message.get_mut("params").map_or(Value::Null, Value::take);
    let incoming_message = match (method, id) {
        (Some(method), Some(id)) => Incoming::Request { id, method, params },
        (Some(method), None) => Incoming::Notification { method, params },
        (None, Some(id)) => {
            let id = id.as_u64();
            let Some(waiter) = id.and_then(|id| lock(pending).as_mut()?.remove(&id)) else {
                eprintln!("acp: a result for no call, ignored: {message}");
                return;
            };
            let result = match message.get("error") {
                Some(error) => Err(RpcError::new(
                    error["code"].as_i64().unwrap_or(RpcError::MALFORMED),
                    error["message"].as_str().unwrap_or_default(),
                )),
                None => Ok(message.get_mut("result").map_or(Value::Null, Value::take)),
            };
            let _ = waiter.send(result);
            return;
        }
        (None, None) => {
            eprintln!("acp: neither a call nor a result, ignored: {message}");
            return;
        }
    };
    let _ = incoming.send(incoming_message).await;
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().expect("no lock holder panics")
}
