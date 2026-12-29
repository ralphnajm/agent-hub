//! What the helper writes, one JSON object a line, as `helper/src/protocol.ts`
//! has it: change both together. What the app doesn't know is ignored.

use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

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
    /// The message being written is started over: what was said of it is gone.
    Dropped,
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
        #[serde(default)]
        args: Value,
    },
    /// The answer to a `tool_call` isn't needed any more.
    ToolCancel {
        id: String,
    },
    Steered {
        id: String,
        taken: bool,
    },
    TokenNeeded {
        provider: String,
        refused: Option<i64>,
    },
    /// `provider` is whose plan's they are: `ChatGPT`'s when left out.
    Limits {
        limits: Limits,
        provider: Option<String>,
        charged: Option<Charged>,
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
    /// A bot's conversation is about to be compacted: `text` is what it wrote
    /// for after. Answered with `handoff_done`.
    Handoff {
        text: Option<String>,
    },
    /// The turn is over, and so is the process: always the last message.
    Settled {
        error: Option<String>,
        /// The error passes by itself.
        passing: Option<Passing>,
    },
    #[serde(other)]
    Unknown,
}

/// Why the model's provider failed the turn, when trying again can help.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Passing {
    /// It couldn't be reached.
    Unreachable,
    /// It answered with an error of its own, such as being overloaded.
    Busy,
    /// A kind from a newer helper: the turn just fails.
    #[serde(other)]
    Unknown,
}

/// An entry the agent added to its conversation (`"type": "entry"`), with the
/// entry itself unread: its text is passed on as it is, and may hold what a
/// Rust string can't, such as half of an emoji a tool's output was cut in.
#[derive(Debug, Deserialize)]
pub struct Entry<'a> {
    /// The version of pi's session format.
    pub format: u32,
    #[serde(borrow)]
    pub entry: &'a RawValue,
}

/// What the app needs to know of an entry.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryHead {
    pub id: String,
    pub parent_id: Option<String>,
    /// The message of an entry that is one.
    pub message: Option<EntryMessage>,
    /// Of a compaction: the first entry it keeps.
    pub first_kept_entry_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EntryMessage {
    pub role: String,
}

/// What kind of message a line is.
#[derive(Debug, Deserialize)]
pub struct Kind {
    #[serde(rename = "type")]
    pub kind: String,
}

/// A question of the agent's `ask_user` tool.
#[derive(Debug, Deserialize)]
pub struct Asked {
    pub question: String,
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub options: Vec<AskedOption>,
    #[serde(default)]
    pub multiple: bool,
}

#[derive(Debug, Deserialize)]
pub struct AskedOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// A model a turn can run on, as `--models` lists it too.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Model {
    /// `provider/model`.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub efforts: Vec<String>,
    /// What a turn needs to run it again, for the app to keep and give back.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Context {
    pub used: u64,
    pub max: u64,
}

/// A request charged to usage credits, which the plan's limits were to cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Charged {
    /// When the limit it went past resets (Unix seconds).
    pub until: Option<i64>,
}

/// What a plan says about its limits, `ChatGPT`'s as `--usage` prints it too.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Limits {
    pub plan: Option<String>,
    #[serde(default)]
    pub windows: Vec<Window>,
    /// Every window there is, rather than the ones it changes.
    #[serde(default)]
    pub complete: bool,
    pub credits: Option<Credits>,
    /// Whether the plan refuses work, when it says, and until when (Unix seconds).
    pub limited: Option<bool>,
    pub until: Option<i64>,
    /// The banked resets, of `--usage` only.
    pub resets: Option<Resets>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Resets {
    pub available: u64,
    /// A digest of the account they're of.
    pub account: Option<String>,
    /// Each one, when they could be listed.
    pub credits: Option<Vec<Reset>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reset {
    pub id: String,
    pub title: Option<String>,
    pub expires_at: Option<i64>,
    /// It resets the plan's limits, which `--reset` can ask for.
    pub known: bool,
}

/// What `--reset` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Redeemed {
    Reset,
    AlreadyRedeemed,
    NothingToReset,
    NoCredit,
    /// Another account is signed in than the one that offered it.
    OtherAccount,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    /// `primary` or `secondary` of `ChatGPT`'s; Claude's by its name, such as `five_hour`.
    pub id: String,
    /// The limit it's of, when that's one beside the plan's own.
    pub name: Option<String>,
    /// What users call it, when `minutes` doesn't say.
    pub label: Option<String>,
    pub used_percent: f64,
    pub minutes: Option<u64>,
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Credits {
    pub has: bool,
    pub unlimited: bool,
    pub balance: Option<f64>,
}
