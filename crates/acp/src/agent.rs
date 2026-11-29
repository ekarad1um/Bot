//! The client side of ACP's session methods, over one connection.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::rpc::{Rpc, RpcError};
use crate::wire::{McpServer, NewSession, Steered, StopReason, VERSION};

/// What an agent said it can do when it was initialized.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Abilities {
    /// `session/resume`.
    pub resume: bool,
    /// `session/close`.
    pub close: bool,
    /// `systemPrompt` on `session/new`.
    pub system_prompt: bool,
    /// MCP servers over HTTP.
    pub http_mcp: bool,
    /// The `_session/steering` extension.
    pub steering: bool,
}

/// An initialized agent.
#[derive(Clone)]
pub struct Agent {
    rpc: Rpc,
    /// What it can do.
    pub can: Abilities,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptResponse {
    stop_reason: StopReason,
}

#[derive(Deserialize)]
struct SteerResponse {
    outcome: Steered,
}

impl Agent {
    /// Says hello. We offer form elicitation only: no `fs`, no `terminal`, no URL mode.
    pub async fn initialize(rpc: Rpc) -> Result<Agent, RpcError> {
        let hello = json!({
            "protocolVersion": VERSION,
            "clientCapabilities": {"elicitation": {"form": {}}},
            "clientInfo": {"name": "bot", "version": env!("CARGO_PKG_VERSION")},
        });
        let answer: Value = rpc.call("initialize", hello).await?;
        let version = &answer["protocolVersion"];
        if version != VERSION {
            let message = format!("the agent speaks ACP {version}, not {VERSION}");
            return Err(RpcError::new(RpcError::MALFORMED, message));
        }
        let offered = |pointer: &str| {
            answer
                .pointer(pointer)
                .is_some_and(|v| !v.is_null() && *v != false)
        };
        let session = "/agentCapabilities/sessionCapabilities";
        let can = Abilities {
            resume: offered(&format!("{session}/resume")),
            close: offered(&format!("{session}/close")),
            system_prompt: offered(&format!("{session}/systemPrompt")),
            http_mcp: offered("/agentCapabilities/mcpCapabilities/http"),
            steering: answer.pointer("/_meta/steering/supported") == Some(&json!(true)),
        };
        Ok(Agent { rpc, can })
    }

    /// Opens a session. The instructions go in its system prompt, appended, when the agent takes one;
    /// otherwise the caller puts them at the top of the first prompt.
    pub async fn new_session(
        &self,
        cwd: &Path,
        mcp: &[McpServer],
        instructions: Option<&str>,
    ) -> Result<NewSession, RpcError> {
        let cwd = cwd
            .to_str()
            .ok_or_else(|| RpcError::new(RpcError::MALFORMED, "the path is not UTF-8"))?;
        let mut params = json!({
            "cwd": cwd,
            "mcpServers": mcp.iter().map(McpServer::to_json).collect::<Vec<_>>(),
        });
        if let (Some(text), true) = (instructions, self.can.system_prompt) {
            params["systemPrompt"] =
                json!({"mode": "append", "content": [{"type": "text", "text": text}]});
        }
        self.rpc.call("session/new", params).await
    }

    /// Sets a session option, such as its mode.
    pub async fn set_option(&self, session: &str, key: &str, value: &str) -> Result<(), RpcError> {
        let params = json!({"sessionId": session, "configId": key, "value": value});
        self.call("session/set_config_option", params).await
    }

    /// Runs a prompt turn and returns why it ended. Its progress arrives meanwhile as `session/update`.
    pub async fn prompt(&self, session: &str, text: &str) -> Result<StopReason, RpcError> {
        let params = json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]});
        let response: PromptResponse = self.rpc.call("session/prompt", params).await?;
        Ok(response.stop_reason)
    }

    /// Asks the agent to end its turn; the prompt then ends with `cancelled`.
    pub async fn cancel(&self, session: &str) -> Result<(), RpcError> {
        let params = json!({"sessionId": session});
        self.rpc.notify("session/cancel", params).await
    }

    /// Adds text to the running turn, for an agent that advertises `steering`. An idle agent leaves the text
    /// unused, with [`Steered::PromptRequired`], so it goes out as the next prompt.
    pub async fn steer(&self, session: &str, text: &str) -> Result<Steered, RpcError> {
        let params = json!({
            "sessionId": session,
            "prompt": [{"type": "text", "text": text}],
            "_meta": {"steering": {"idleBehavior": "promptRequired"}},
        });
        let response: SteerResponse = self.rpc.call("_session/steering", params).await?;
        Ok(response.outcome)
    }

    /// Closes a session, for an agent that offers `session/close`.
    pub async fn close(&self, session: &str) -> Result<(), RpcError> {
        let params = json!({"sessionId": session});
        self.call("session/close", params).await
    }

    /// Answers one of the agent's requests.
    pub async fn reply(&self, id: Value, result: Result<Value, RpcError>) -> Result<(), RpcError> {
        self.rpc.reply(id, result).await
    }

    /// A call whose result the client does not read.
    async fn call(&self, method: &str, params: Value) -> Result<(), RpcError> {
        self.rpc.call::<Value>(method, params).await.map(drop)
    }
}
