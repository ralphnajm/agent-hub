//! The adapters the app drives agents with: the one place that knows which
//! adapter speaks to each [`AgentKind`].

use std::path::Path;

use anyhow::Context as _;
use ar_agents::mcp::Secret;
use ar_agents::title::TitleRequest;
use ar_agents::{Adapter, AgentKind, DetectedAgent, FileEdit, ModelOption, Provider, Session, StartOptions};
use ar_claude_sdk::Sdk;
use ar_store::settings::Settings;

mod nearest;

pub use nearest::{Use, asked, asked_itself, by_age, moved, nearest};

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

/// Starts a session with `agent` in `cwd`: Claude Code and Codex over ACP, through the adapters that
/// come with the app, and Agent Hub's own as its adapter does. Claude Code's needs the `sdk`, kept
/// as long as the session.
pub fn launch(agent: &DetectedAgent, cwd: &Path, options: &StartOptions, sdk: Option<Sdk>) -> anyhow::Result<Session> {
    let name = agent.kind.name();
    if agent.kind == AgentKind::Hub {
        return HUB.launch(agent, cwd, options);
    }
    anyhow::ensure!(agent.path.is_file(), "Could not start {}", agent.path.display());
    let adapters = ar_agents::adapters_path()
        .with_context(|| format!("A part of Agent Hub that runs {name} is missing. Install Agent Hub again."))?;
    let mut options = options.clone();
    if let Some(sdk) = &sdk {
        options.env.push((ar_acp::CLAUDE_SDK.to_owned(), Secret::new(sdk.folder.display().to_string())));
    }
    // The stand-ins in the app's tests, and the adapters, keep their files away from the user's own.
    #[cfg(test)]
    {
        let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/adapters/tests/home");
        std::fs::create_dir_all(home.join(".codex"))?;
        for (name, folder) in [("HOME", home.clone()), ("CODEX_HOME", home.join(".codex"))] {
            options.env.push((name.to_owned(), Secret::new(folder.display().to_string())));
        }
        options.env.push(("CLAUDE_CONFIG_DIR".to_owned(), Secret::new(home.join(".claude").display().to_string())));
    }
    let session = ar_acp::launch(agent, &adapters, cwd, &options)?;
    session.hold(sdk);
    Ok(session)
}

/// Whether the app runs `agent`: its program is there and the app can drive it.
pub fn offered(agent: &DetectedAgent) -> bool {
    !agent.is_missing() && supported(agent.kind)
}

/// What chats and tickets that name no agent start on: Agent Hub's own, or the
/// one of `agents` whose model the user made the default.
pub fn for_new_work(agents: &[DetectedAgent]) -> AgentKind {
    let own = || own_default().map(|(agent, _)| agent);
    let there = |kind: &AgentKind| agents.iter().any(|agent| agent.kind == *kind && offered(agent));
    old_agent_hook().or_else(|| own().filter(there)).unwrap_or(AgentKind::Hub)
}

/// What bots run on: Agent Hub's own agent, whatever the default is.
pub fn for_bots() -> AgentKind {
    old_agent_hook().unwrap_or(AgentKind::Hub)
}

/// The default model when it's Claude Code's or Codex's own, with its agent.
fn own_default() -> Option<(AgentKind, String)> {
    crate::data::settings().read(|settings| settings.own_default().map(|(agent, model)| (agent, model.to_owned())))
}

/// The agent the checks have new work start on instead of Agent Hub's own
/// (debug builds, `AR_TEST_AGENT=claude`), bots included.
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

/// [`successor`] for a bot's own thread, which goes on on what bots run on
/// ([`for_bots`]) also while `kind` is offered.
pub fn bots_successor(kind: AgentKind, agents: &[DetectedAgent]) -> Option<AgentKind> {
    let own = for_bots();
    let there = kind != own && agents.iter().any(|agent| agent.kind == own && offered(agent));
    if there { Some(own) } else { successor(kind, agents) }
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

/// [`default_model`] by its id, only when the user set one. When that's a model
/// of Claude Code's or Codex's own, it's the nearest there is to it here.
pub fn set_default(models: &[ModelOption]) -> Option<String> {
    if let Some((agent, model)) = own_default() {
        return nearest(agent, Some(&model), None, models, Use::Chat)?.0.model;
    }
    let set = crate::data::settings().read(|settings| settings.default_model.clone())?;
    if models.is_empty() {
        return Some(set);
    }
    nearest(AgentKind::Hub, Some(&set), None, models, Use::Chat)?.0.model
}

/// The model that work on `kind` with none named starts on when the user set
/// one: the default model where it's `kind`'s, as `models`, those `kind` lists,
/// has it. None leaves the agent its own default.
pub fn default_of(kind: AgentKind, models: &[ModelOption]) -> Option<String> {
    if kind == AgentKind::Hub {
        return set_default(models);
    }
    own_default().filter(|(agent, _)| *agent == kind).map(|(_, model)| model)
}

/// What a ticket that names no agent runs on, among `agents`; `models` are those
/// Agent Hub's own agent lists. The `strongest` is left to its agent ([`ticket_model`]).
pub fn default_ticket_spec(strongest: bool, agents: &[DetectedAgent], models: &[ModelOption]) -> ar_tasks::AgentSpec {
    let kind = for_new_work(agents);
    // The checks' agent runs as if it were named.
    let model = if strongest || old_agent_hook().is_some() { None } else { default_of(kind, models) };
    ar_tasks::AgentSpec { kind, model, effort: None }
}

/// The model a ticket's work starts on with `spec`: the one it names, as
/// it is; else the strongest when the ticket asks for it (`strongest`), of the
/// default model's provider on Agent Hub's own agent; else the default model on
/// that one, and on the others ([`Adapter::ticket_model`]) their own default (none).
/// `models` are those its agent offers.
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
    fn an_installed_agent_is_offered_and_bots_go_on_with_hub() {
        let there = |kind| DetectedAgent { kind, path: std::path::PathBuf::from("agent"), version: None };
        let (claude, codex, hub) = (AgentKind::Claude, AgentKind::Codex, AgentKind::Hub);
        // Whatever the settings say was on.
        assert!(offered(&there(claude)) && offered(&there(codex)) && offered(&there(hub)));
        assert!(!offered(&DetectedAgent::missing(codex)));
        let agents = [there(claude), DetectedAgent::missing(codex), there(hub)];
        // Work goes on on its own agent while that's there.
        assert_eq!(successor(claude, &agents), None);
        assert_eq!(successor(codex, &agents), Some(hub));
        // A bot's never does, unless Hub isn't there.
        assert_eq!(bots_successor(claude, &agents), Some(hub));
        assert_eq!(bots_successor(codex, &agents), Some(hub));
        assert_eq!(bots_successor(hub, &agents), None);
        assert_eq!(bots_successor(claude, &agents[..1]), None);
    }

    #[test]
    fn each_agents_edits_show_whoever_has_the_thread_now() {
        let claude = r#"{"file_path":"a.txt","old_string":"a","new_string":"b"}"#;
        let codex = r#"{"changes":[{"path":"a.txt","kind":{"type":"update"},"diff":"@@ -1 +1 @@\n-a\n+b\n"}]}"#;
        let hub = r#"{"path":"a.txt","edits":[{"oldText":"a","newText":"b"}]}"#;
        for (name, input) in [("Edit", claude), ("Edit", codex), ("edit", hub)] {
            let found = edits(name, input);
            assert_eq!(found.len(), 1, "{name} {input}");
            assert_eq!(found[0].path, Path::new("a.txt"));
            assert!(found[0].old.contains('a') && found[0].new.contains('b'), "{found:?}");
        }
        assert_eq!(edits("Bash", r#"{"command":"ls"}"#), Vec::new());
    }

    #[test]
    fn a_ticket_runs_each_agents_own_default_unless_it_names_a_model_or_asks_for_the_strongest() {
        let spec =
            |kind, model: Option<&str>| ar_tasks::AgentSpec { kind, model: model.map(str::to_owned), effort: None };
        // Claude Code and Codex run what the user has them on.
        assert_eq!(ticket_model(&spec(AgentKind::Claude, None), false, &[]), None);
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
