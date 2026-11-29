//! JSON-RPC over a pipe: results reach their calls, the agent's own messages arrive in order, and a closed
//! connection fails what was waiting instead of hanging.

use acp::{Incoming, Rpc, RpcError};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};

struct Peer {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
}

impl Peer {
    async fn next(&mut self) -> Value {
        let line = self.lines.next_line().await.unwrap().expect("a line");
        serde_json::from_str(&line).unwrap()
    }

    async fn say(&mut self, text: &str) {
        self.write
            .write_all(format!("{text}\n").as_bytes())
            .await
            .unwrap();
    }
}

fn connect() -> (Rpc, tokio::sync::mpsc::Receiver<Incoming>, Peer) {
    let (client, agent) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(client);
    let (rpc, incoming) = Rpc::start(read, write);
    let (read, write) = tokio::io::split(agent);
    let lines = BufReader::new(read).lines();
    (rpc, incoming, Peer { lines, write })
}

#[tokio::test]
async fn results_reach_their_calls_and_the_rest_arrives_in_order() {
    let (rpc, mut incoming, mut agent) = connect();
    let first = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.call::<Value>("a/one", json!({"n": 1})).await }
    });
    let one = agent.next().await;
    let second = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.call::<Value>("a/two", json!({})).await }
    });
    let two = agent.next().await;
    assert_eq!(
        (one["method"].as_str(), one["params"]["n"].as_i64()),
        (Some("a/one"), Some(1))
    );
    assert_ne!(one["id"], two["id"]);
    agent
        .say(r#"{"jsonrpc":"2.0","method":"session/update","params":{"n":1}}"#)
        .await;
    agent
        .say(
            r#"{"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{"n":2}}"#,
        )
        .await;
    // Answered out of order.
    agent
        .say(&json!({"jsonrpc": "2.0", "id": two["id"], "result": {"is": "two"}}).to_string())
        .await;
    agent
        .say(&json!({"jsonrpc": "2.0", "id": one["id"], "result": {"is": "one"}}).to_string())
        .await;
    assert_eq!(first.await.unwrap(), Ok(json!({"is": "one"})));
    assert_eq!(second.await.unwrap(), Ok(json!({"is": "two"})));
    let update = Incoming::Notification {
        method: "session/update".into(),
        params: json!({"n": 1}),
    };
    assert_eq!(incoming.recv().await, Some(update));
    let Some(Incoming::Request { id, method, .. }) = incoming.recv().await else {
        panic!("the agent's request");
    };
    assert_eq!(
        (id.clone(), method.as_str()),
        (json!("p1"), "session/request_permission")
    );
    rpc.reply(id, Ok(json!({"answer": 1}))).await.unwrap();
    assert_eq!(
        agent.next().await,
        json!({"jsonrpc": "2.0", "id": "p1", "result": {"answer": 1}})
    );
    rpc.reply(
        json!(7),
        Err(RpcError {
            code: -32601,
            message: "no".into(),
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        agent.next().await,
        json!({"jsonrpc": "2.0", "id": 7, "error": {"code": -32601, "message": "no"}})
    );
}

#[tokio::test]
async fn an_error_result_fails_its_call_and_what_is_not_json_is_skipped() {
    let (rpc, mut incoming, mut agent) = connect();
    let call = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.call::<Value>("a/b", json!({})).await }
    });
    let request = agent.next().await;
    agent.say("Starting agent v1.2…").await;
    agent.write.write_all(b"Latin-1: caf\xe9\n").await.unwrap();
    agent
        .say(r#"{"jsonrpc":"2.0","method":"session/update","params":{}}"#)
        .await;
    let error = json!({"code": -32602, "message": "bad params"});
    agent
        .say(&json!({"jsonrpc": "2.0", "id": request["id"], "error": error}).to_string())
        .await;
    let failed = RpcError {
        code: -32602,
        message: "bad params".into(),
    };
    assert_eq!(call.await.unwrap(), Err(failed));
    assert!(matches!(
        incoming.recv().await,
        Some(Incoming::Notification { .. })
    ));
}

#[tokio::test]
async fn a_result_of_the_wrong_shape_is_an_error() {
    let (rpc, _incoming, mut agent) = connect();
    let call = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.call::<u64>("a/b", json!({})).await }
    });
    let request = agent.next().await;
    agent
        .say(&json!({"jsonrpc": "2.0", "id": request["id"], "result": "seven"}).to_string())
        .await;
    let error = call.await.unwrap().unwrap_err();
    assert_eq!(error.code, RpcError::MALFORMED, "{error}");
}

#[tokio::test]
async fn a_closed_connection_fails_waiting_calls_and_closes_the_incoming_channel() {
    let (rpc, mut incoming, mut agent) = connect();
    let call = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.call::<Value>("session/prompt", json!({})).await }
    });
    agent.next().await;
    drop(agent);
    let five = std::time::Duration::from_secs(5);
    let failed = tokio::time::timeout(five, call).await;
    let failed = failed.expect("the call fails, not hangs").unwrap();
    assert_eq!(failed.unwrap_err().code, RpcError::GONE);
    let closed = tokio::time::timeout(five, incoming.recv()).await;
    assert_eq!(closed.expect("the channel closes, not hangs"), None);
    let late = rpc.call::<Value>("session/prompt", json!({}));
    let late = tokio::time::timeout(five, late).await;
    let late = late.expect("a call made after it closed fails too, not hangs");
    assert_eq!(late.unwrap_err().code, RpcError::GONE);
}
