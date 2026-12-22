//! What the helper writes, one JSON object a line, as `helper/src/protocol.ts`
//! has it: change both together. What the app doesn't know is ignored.

use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum FromHelper {
    Ready {
        session_id: String,
        model: Option<String>,
        effort: Option<String>,
        #[serde(default)]
        models: Vec<Model>,
    },
    TextStart,
    Text {
        delta: String,
    },
    ThinkingStart,
    Thinking {
        delta: String,
    },
    /// A tool starts, whoever runs it.
    ToolStart {
        id: String,
        name: String,
        #[serde(default)]
        args: Value,
    },
    ToolEnd {
        id: String,
        #[serde(default)]
        output: String,
        #[serde(default)]
        is_error: bool,
    },
    /// The app is to run its tool `name`, and answer with a `tool_result`.
    ToolCall {
        id: String,
        name: String,
    },
    /// The answer to a `tool_call` isn't needed any more.
    ToolCancel {
        id: String,
    },
    /// An entry the agent added to its conversation.
    Entry,
    Steered {
        id: String,
        taken: bool,
    },
    TokenNeeded {
        provider: String,
    },
    Usage {
        tokens: u64,
        cost_usd: f64,
        context: Option<Context>,
    },
    Compacted {
        tokens_before: Option<u64>,
        tokens_after: Option<u64>,
    },
    /// The turn is over, and so is the process: always the last message.
    Settled {
        error: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

/// A model a turn can run on, as `--models` lists it too.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Model {
    /// `provider/model`.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub efforts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Context {
    pub used: u64,
    pub max: u64,
}
