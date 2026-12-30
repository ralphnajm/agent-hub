//! The adapters the app drives agents with: the one place that knows which
//! adapter speaks to each [`AgentKind`].

use ar_agents::title::TitleRequest;
use ar_agents::{Adapter, AgentKind, DetectedAgent, FileEdit, ModelOption, Provider};
use ar_store::settings::Settings;

mod nearest;

pub use nearest::{Use, asked, by_age, moved, nearest};

static CLAUDE: ar_claude::ClaudeAdapter = ar_claude::ClaudeAdapter;
static CODEX: ar_codex::CodexAdapter = ar_codex::CodexAdapter;
static HUB: ar_pi::PiAdapter = ar_pi::PiAdapter::new(&crate::chatgpt::ACCOUNT, claude_command);

/// The `claude` that turns of Agent Hub's own agent on Claude run: the
/// settings' command, else the one found, whether or not Claude Code is on.
pub fn claude_command() -> Option<std::path::PathBuf> {
    let set = crate::data::settings().read(|settings| settings.agent_defaults(AgentKind::Claude).path);
    set.filter(|path| path.is_file()).or_else(|| ar_agents::program_path(AgentKind::Claude))
}

/// The adapter for `kind`; `None` for an agent the app can detect but not drive yet.
#[expect(clippy::unnecessary_wraps, reason = "agents the app detects but can't drive yet have no adapter")]
pub fn adapter(kind: AgentKind) -> Option<&'static dyn Adapter> {
    match kind {
        AgentKind::Claude => Some(&CLAUDE),
        AgentKind::Codex => Some(&CODEX),
        AgentKind::Hub => Some(&HUB),
    }
}

/// Whether the app runs `agent`: its program is there, threads run on it
/// ([`Settings::agent_enabled`]) and the app can drive it.
pub fn offered(agent: &DetectedAgent) -> bool {
    !agent.is_missing()
        && supported(agent.kind)
        && crate::data::settings().read(|settings| settings.agent_enabled(agent.kind))
}

/// What new chats, bots and tickets without a model run on: Agent Hub's own agent.
/// The checks of what threads from before still do have them start on one of the
/// others (debug builds, `AR_TEST_AGENT=claude`), for as long as those can run.
pub fn for_new_work() -> AgentKind {
    old_agent_hook().unwrap_or(AgentKind::Hub)
}

/// The agent the checks have new work start on instead of Agent Hub's own.
pub fn old_agent_hook() -> Option<AgentKind> {
    let named = if cfg!(debug_assertions) { std::env::var("AR_TEST_AGENT").ok() } else { None };
    AgentKind::ALL.into_iter().find(|kind| Some(kind.id()) == named.as_deref())
}

/// Who takes over the threads and tickets of `kind` while it isn't offered,
/// among `agents`: Agent Hub's own, when that is. None while `kind` is offered.
pub fn successor(kind: AgentKind, agents: &[DetectedAgent]) -> Option<AgentKind> {
    let is_offered = |kind| agents.iter().any(|agent| agent.kind == kind && offered(agent));
    (!is_offered(kind) && is_offered(AgentKind::Hub)).then_some(AgentKind::Hub)
}

/// The changes the call `name` makes to files, in whichever agent's format it
/// is: a thread keeps the calls of every agent it has run on.
pub fn edits(name: &str, input: &str) -> Vec<FileEdit> {
    let adapters = AgentKind::ALL.into_iter().filter_map(adapter);
    adapters.map(|adapter| adapter.edits(name, input)).find(|edits| !edits.is_empty()).unwrap_or_default()
}

/// The agent whose program and sign-in a turn of `kind` on `plan` runs on:
/// Claude Code for Claude's plan, else `kind` itself.
pub fn runs_on(kind: AgentKind, plan: Option<Provider>) -> AgentKind {
    if plan == Some(Provider::Claude) { AgentKind::Claude } else { kind }
}

/// The agents the plans' usage is read through: the `enabled` ones, and Claude
/// Code's while Agent Hub's own agent is on, which runs Claude on the same plan.
pub fn for_usage(enabled: &[DetectedAgent], detected: &[DetectedAgent]) -> Vec<DetectedAgent> {
    let mut agents = enabled.to_vec();
    let has = |kind| agents.iter().any(|agent| agent.kind == kind);
    if has(AgentKind::Hub)
        && !has(AgentKind::Claude)
        && let Some(claude) = detected.iter().find(|agent| agent.kind == AgentKind::Claude)
    {
        agents.push(claude.clone());
        agents.sort_by_key(|agent| agent.kind);
    }
    agents
}

/// An agent with one of its models, in a few words: "Claude Opus", "Codex
/// GPT-6.2-Sol"; the agent's name alone without a model, or with its default one.
/// Agent Hub's own agent goes by its model alone.
pub fn label(kind: AgentKind, model: Option<&ModelOption>) -> String {
    let brand = match kind {
        AgentKind::Claude => "Claude",
        AgentKind::Codex => "Codex",
        AgentKind::Hub => {
            return model.map_or_else(|| kind.name().to_owned(), |model| model_name(&model.name).to_owned());
        }
    };
    match model.map(|model| model.name.trim()) {
        Some(name) if name.is_empty() || name.to_lowercase().starts_with("default") => kind.name().to_owned(),
        Some(name) if name.to_lowercase().starts_with(&brand.to_lowercase()) => name.to_owned(),
        Some(name) => format!("{brand} {name}"),
        None => kind.name().to_owned(),
    }
}

/// The model a name in the list stands for: "Claude Opus 5.6" for "Default
/// (Claude Opus 5.6)", else the name as it is.
pub fn model_name(name: &str) -> &str {
    let name = name.trim();
    name.strip_prefix("Default (").and_then(|name| name.strip_suffix(')')).unwrap_or(name)
}

/// The model that work without one starts on, of those Agent Hub's own agent
/// lists (`models`): the default the user set, or the nearest there is to it,
/// else the first it lists, which is the one it picks by itself.
pub fn default_model(models: &[ModelOption]) -> Option<&ModelOption> {
    let set = set_default(models).and_then(|id| models.iter().find(|model| model.id == id));
    set.or(models.first())
}

/// [`default_model`] by its id, only when the user set one.
pub fn set_default(models: &[ModelOption]) -> Option<String> {
    let set = crate::data::settings().read(|settings| settings.default_model.clone())?;
    if models.is_empty() {
        return Some(set);
    }
    nearest(AgentKind::Hub, Some(&set), None, models, Use::Chat)?.0.model
}

/// The model a ticket's work starts on with `spec`: the one it names, as
/// it is; else the strongest when the ticket asks for it (`strongest`), of the
/// default model's provider on Agent Hub's own agent; else the default model,
/// or an old agent's own setup for a ticket's work ([`Adapter::ticket_model`]).
/// `models` are those its agent offers. None for the agent's own default.
pub fn ticket_model(spec: &ar_tasks::AgentSpec, strongest: bool, models: &[ModelOption]) -> Option<String> {
    let own = || {
        if !strongest {
            return set_default(models);
        }
        let agent = match AgentKind::Hub.plan(Some(&default_model(models)?.id))? {
            Provider::Claude => AgentKind::Claude,
            Provider::ChatGpt => AgentKind::Codex,
        };
        nearest(agent, None, None, models, Use::Ticket { strongest })?.0.model
    };
    let model = spec.model.clone().or_else(|| match spec.kind {
        AgentKind::Hub => own(),
        kind => adapter(kind)?.ticket_model(strongest),
    });
    if strongest && model.is_none() {
        tracing::warn!("{} has no strongest model to run a ticket on: it runs its default", spec.kind.name());
    }
    model
}

/// A short name for a chat from its first message and reply, asked of its
/// agent's CLI ([`Adapter::name_chat`]). Blocks while the CLI answers: call
/// it off the UI thread. A failure is logged and answers `None`, which
/// leaves the chat the name it has.
pub fn name_chat(agent: &DetectedAgent, request: &TitleRequest) -> Option<String> {
    match adapter(agent.kind)?.name_chat(agent, request) {
        Ok(name) => {
            if name.is_none() {
                tracing::info!("{} gave no usable name for a chat", agent.kind.name());
            }
            name
        }
        Err(err) => {
            tracing::info!("Could not ask {} for a chat's name: {err:#}", agent.kind.name());
            None
        }
    }
}

/// Whether the app can drive `kind` yet; others are only detected.
pub fn supported(kind: AgentKind) -> bool {
    adapter(kind).is_some()
}

/// `detected`, with the commands the settings name in place of those found
/// on `PATH`. A command that isn't there leaves the one found.
pub fn with_settings_paths(mut detected: Vec<DetectedAgent>, settings: &Settings) -> Vec<DetectedAgent> {
    for kind in AgentKind::ALL {
        let Some(path) = settings.agent_defaults(kind).path else { continue };
        if let Some(agent) = ar_agents::detect_at(kind, &path) {
            detected.retain(|found| found.kind != kind);
            detected.push(agent);
        } else {
            tracing::warn!("No {} at {}; using the one found", kind.name(), path.display());
        }
    }
    detected.sort_by_key(|agent| agent.kind);
    detected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_is_named_with_its_model() {
        let model = |name: &str| ModelOption {
            id: name.to_lowercase(),
            model: None,
            name: name.to_owned(),
            efforts: Vec::new(),
            detail: None,
        };
        assert_eq!(label(AgentKind::Claude, Some(&model("Opus 5.5"))), "Claude Opus 5.5");
        assert_eq!(label(AgentKind::Codex, Some(&model("GPT-6.2-Sol"))), "Codex GPT-6.2-Sol");
        // A model already named after its agent isn't named twice.
        assert_eq!(label(AgentKind::Claude, Some(&model("Claude Opus"))), "Claude Opus");
        // No model, or the agent's own choice: the agent's name.
        assert_eq!(label(AgentKind::Claude, None), AgentKind::Claude.name());
        assert_eq!(label(AgentKind::Codex, Some(&model("Default (recommended)"))), AgentKind::Codex.name());
        // On Hub it's the model that counts, its provider's default one by its name.
        assert_eq!(label(AgentKind::Hub, Some(&model("GPT-6.2 Sol"))), "GPT-6.2 Sol");
        assert_eq!(label(AgentKind::Hub, Some(&model("Default (Claude Opus 5.6)"))), "Claude Opus 5.6");
    }

    #[test]
    fn each_agents_edits_show_whoever_has_the_thread_now() {
        let claude = r#"{"file_path":"a.txt","old_string":"a","new_string":"b"}"#;
        let codex = r#"{"changes":[{"path":"a.txt","kind":{"type":"update"},"diff":"@@ -1 +1 @@\n-a\n+b\n"}]}"#;
        let hub = r#"{"path":"a.txt","edits":[{"oldText":"a","newText":"b"}]}"#;
        for (name, input) in [("Edit", claude), ("Edit", codex), ("edit", hub)] {
            let found = edits(name, input);
            assert_eq!(found.len(), 1, "{name} {input}");
            assert_eq!(found[0].path, std::path::Path::new("a.txt"));
            assert!(found[0].old.contains('a') && found[0].new.contains('b'), "{found:?}");
        }
        assert_eq!(edits("Bash", r#"{"command":"ls"}"#), Vec::new());
    }

    #[test]
    fn a_ticket_runs_each_agents_own_profile_unless_it_names_a_model_or_asks_for_the_strongest() {
        let spec =
            |kind, model: Option<&str>| ar_tasks::AgentSpec { kind, model: model.map(str::to_owned), effort: None };
        // Claude Code works on Sonnet; Codex runs its recommended model.
        assert_eq!(ticket_model(&spec(AgentKind::Claude, None), false, &[]).as_deref(), Some("sonnet"));
        assert_eq!(ticket_model(&spec(AgentKind::Codex, None), false, &[]), None);
        // The strongest: Fable 5.2, Astra.
        assert_eq!(ticket_model(&spec(AgentKind::Claude, None), true, &[]).as_deref(), Some("fable"));
        assert_eq!(ticket_model(&spec(AgentKind::Codex, None), true, &[]).as_deref(), Some("gpt-6.2-astra"));
        // Agent Hub's own agent goes by what it offers now.
        let astra = [ModelOption {
            id: "openai-codex/gpt-6.3-astra".into(),
            model: None,
            name: "GPT-6.3 Astra".into(),
            efforts: Vec::new(),
            detail: None,
        }];
        let hub = |model| spec(AgentKind::Hub, model);
        assert_eq!(ticket_model(&hub(None), true, &astra).as_deref(), Some("openai-codex/gpt-6.3-astra"));
        assert_eq!(ticket_model(&hub(None), false, &astra), None);
        assert_eq!(ticket_model(&hub(None), true, &[]), None);
        // A model named wins over both.
        for strongest in [false, true] {
            assert_eq!(
                ticket_model(&spec(AgentKind::Claude, Some("sonnet")), strongest, &[]).as_deref(),
                Some("sonnet")
            );
            assert_eq!(
                ticket_model(&spec(AgentKind::Codex, Some("gpt-6.2-sol")), strongest, &[]).as_deref(),
                Some("gpt-6.2-sol")
            );
        }
    }
}
