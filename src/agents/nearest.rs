//! What an agent, model and effort, as someone says them, are: the one place
//! that turns a short name such as `opus`, or a model that's gone since, into a
//! model there is now, on Agent Hub's own agent or on Claude Code or Codex
//! themselves, and `claude` or `codex` into a model on Agent Hub's own where
//! they aren't there.

use ar_agents::{AgentKind, ModelOption, Provider};
use ar_tasks::AgentSpec;

/// The effort levels any model takes, lowest first.
const EFFORTS: [&str; 9] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];

/// What a model is for, which decides one that isn't named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// A ticket's work, on its provider's strongest model when it asks for that.
    Ticket { strongest: bool },
    /// A chat's, or a bot's.
    Chat,
    /// A ticket's planner.
    Plan,
}

/// How a model was arrived at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Took {
    /// The one named, or the usual one with none named.
    Asked,
    /// The newest of the named one's family, itself not there.
    Family,
    /// The provider's usual one: nothing like the named one is there.
    Usual,
}

/// The provider an agent's name stands for; Hub's says none.
fn provider_of(agent: AgentKind) -> Option<Provider> {
    match agent {
        AgentKind::Claude => Some(Provider::Claude),
        AgentKind::Codex => Some(Provider::ChatGpt),
        AgentKind::Hub => None,
    }
}

/// The models of `models` on `provider`'s plan, all of them without one.
fn on(provider: Option<Provider>, models: &[ModelOption]) -> Vec<&ModelOption> {
    let is_on = |model: &&ModelOption| provider.is_none() || AgentKind::Hub.plan(Some(&model.id)) == provider;
    models.iter().filter(is_on).collect()
}

/// A model's id or name as people vary it: `claude-code/claude-opus-5-6`,
/// `Claude Opus 5.6` and `opus-5.6` are one.
fn plain(name: &str) -> String {
    let name = name.trim().to_lowercase().replace([' ', '.', '_'], "-");
    let name = name.rsplit('/').next().unwrap_or_default();
    name.strip_prefix("claude-").unwrap_or(name).to_owned()
}

/// The words of a model's id that name its family: `opus`, `sol`. The
/// providers' own names and `default` are nobody's family.
fn family(id: &str) -> impl Iterator<Item = String> {
    let words: Vec<String> = plain(id).split(['-', '[', ']']).map(str::to_owned).collect();
    let names = |word: &String| {
        word.len() > 2
            && word.chars().all(|c| c.is_ascii_alphabetic())
            && !["claude", "gpt", "default", "latest"].contains(&word.as_str())
    };
    words.into_iter().filter(names)
}

/// The id of the model `option` runs: Claude Code's `opus` says which it is only by that.
fn runs(option: &ModelOption) -> &str {
    option.model.as_deref().unwrap_or(&option.id)
}

/// The newest model of the family `word` among `models`.
fn newest<'a>(word: &str, models: &[&'a ModelOption]) -> Option<&'a ModelOption> {
    let of_family = models.iter().filter(|model| family(runs(model)).any(|name| name == word));
    // The first listed of equals: an alias may stand beside the model it names.
    of_family.rev().max_by_key(|model| ar_pi::model_version(runs(model))).copied()
}

/// `models` as they're offered to pick from: the newest of each family, then the rest. A
/// provider's default is one of them under another name, so it goes by its own, once.
pub fn by_age(models: &[ModelOption]) -> (Vec<ModelOption>, Vec<ModelOption>) {
    let is_alias = |model: &ModelOption| plain(&model.id) == "default";
    let named = |name: &str| models.iter().any(|model| !is_alias(model) && model.name == name);
    let own_name = |model: &ModelOption| super::model_name(&model.name).to_owned();
    let listed: Vec<ModelOption> = models
        .iter()
        .filter(|model| !is_alias(model) || !named(&own_name(model)))
        .map(|model| ModelOption { name: own_name(model), ..model.clone() })
        .collect();
    let of = |model: &ModelOption| family(runs(model)).collect::<Vec<_>>();
    let is_newest = |model: &ModelOption| {
        let version = ar_pi::model_version(runs(model));
        !listed.iter().any(|other| of(other) == of(model) && ar_pi::model_version(runs(other)) > version)
    };
    listed.iter().cloned().partition(is_newest)
}

/// The model `provider` runs work of `work` on when none is named.
fn usual<'a>(provider: Provider, models: &[&'a ModelOption], work: Use) -> Option<&'a ModelOption> {
    let of = |word| newest(word, models);
    let own = || models.iter().find(|model| plain(&model.id) == "default").copied();
    let found = match (provider, work) {
        (Provider::Claude, Use::Ticket { strongest: true }) => of("fable"),
        (Provider::Claude, Use::Ticket { strongest: false }) => of("sonnet"),
        (Provider::Claude, Use::Plan) => of("opus"),
        (Provider::Claude, Use::Chat) => own(),
        (Provider::ChatGpt, Use::Ticket { strongest: true }) => of("astra"),
        (Provider::ChatGpt, _) => of("sol"),
    };
    found.or_else(own).or_else(|| models.first().copied())
}

/// `effort` on `model`: as it is where the model has it, else the next lower
/// one it has, else its lowest. None stays none.
fn lowered(effort: Option<&str>, model: &ModelOption) -> Option<String> {
    let rank = |effort: &str| EFFORTS.iter().position(|known| *known == effort);
    let wanted = rank(effort?)?;
    let below = model.efforts.iter().rev().find(|effort| rank(effort).is_some_and(|rank| rank <= wanted));
    below.or(model.efforts.first()).cloned()
}

/// Whether `effort` is a level some model takes.
fn is_effort(effort: &str) -> bool {
    EFFORTS.contains(&effort)
}

/// What work of `agent` on `model` with `effort` runs on, on Agent Hub's own
/// agent with its `models`: the same model if it's there, else the newest of
/// its family, else its provider's usual one for `work`. None when the
/// provider has no models there, such as while it's signed out. Agent Hub's own
/// agent with no model named stays so: that's the default model.
pub fn nearest(
    agent: AgentKind,
    model: Option<&str>,
    effort: Option<&str>,
    models: &[ModelOption],
    work: Use,
) -> Option<(AgentSpec, Took)> {
    let provider = provider_of(agent);
    let spec = |model: Option<String>, effort| AgentSpec { kind: AgentKind::Hub, model, effort };
    let model = model.map(str::trim).filter(|model| !model.is_empty());
    let Some(named) = model else {
        let Some(provider) = provider else {
            return Some((spec(None, effort.map(str::to_owned)), Took::Asked));
        };
        let model = usual(provider, &on(Some(provider), models), work)?;
        return Some((spec(Some(model.id.clone()), lowered(effort, model)), Took::Asked));
    };
    // Claude Code's own mix: Opus to plan, Sonnet to work.
    let named = match named {
        "opusplan" if work == Use::Plan => "opus",
        "opusplan" => "sonnet",
        named => named,
    };
    let (model, took) = if let Some(found) = called(named, &on(provider, models)) {
        found
    } else {
        let provider = provider.or_else(|| AgentKind::Hub.plan(Some(named)))?;
        (usual(provider, &on(Some(provider), models), work)?, Took::Usual)
    };
    Some((spec(Some(model.id.clone()), lowered(effort, model)), took))
}

/// The one of `there` that `named` names, by its id, its name or the model it
/// runs, else the newest of its family.
fn called<'a>(named: &str, there: &[&'a ModelOption]) -> Option<(&'a ModelOption, Took)> {
    let is_named = |option: &&&ModelOption| plain(&option.id) == plain(named) || plain(&option.name) == plain(named);
    // Several may run one model, such as a default and that model itself, whose own name says more.
    let runs_it = |option: &&&ModelOption| plain(runs(option)) == plain(named);
    let same = there.iter().find(|option| option.id == named).or_else(|| there.iter().find(is_named));
    if let Some(same) = same.or_else(|| there.iter().find(runs_it)) {
        return Some((same, Took::Asked));
    }
    // The family alone (`opus`) is a name for its newest.
    let alone = family(named).any(|word| word == plain(named));
    let newest = family(named).find_map(|word| newest(&word, there))?;
    Some((newest, if alone { Took::Asked } else { Took::Family }))
}

/// What work from before, of `spec` on Claude Code or Codex, goes on with on
/// Agent Hub's own agent with its `models`: [`nearest`], so its provider stays.
/// Before its models are known, the same model by its id where that says it,
/// else the provider's own default.
///
/// # Errors
/// When the provider isn't signed in: another's model is for someone to pick.
pub fn moved(spec: &AgentSpec, models: &[ModelOption], work: Use) -> Result<AgentSpec, String> {
    if let Some((spec, _)) = nearest(spec.kind, spec.model.as_deref(), spec.effort.as_deref(), models, work) {
        return Ok(spec);
    }
    let provider = provider_of(spec.kind);
    if !models.is_empty() {
        let name = provider.map_or("Its provider", Provider::name);
        return Err(format!("{name} isn't signed in: sign in under Settings › Models, or pick another model"));
    }
    let named = |start: &str| spec.model.as_deref().filter(|model| model.starts_with(start));
    let model = match provider {
        Some(Provider::Claude) => Some(format!("claude-code/{}", named("claude-").unwrap_or("default"))),
        Some(Provider::ChatGpt) => named("gpt-").map(|model| format!("openai-codex/{model}")),
        None => spec.model.clone(),
    };
    // Codex's own levels above the highest there is here.
    let effort =
        spec.effort.as_deref().map(|effort| if ["ultra", "persistent"].contains(&effort) { "max" } else { effort });
    Ok(AgentSpec { kind: AgentKind::Hub, model, effort: effort.map(str::to_owned) })
}

/// What a tool's `agent`, `model` and `effort` come to on Agent Hub's own
/// agent, with what to say when it's another model than the one named.
///
/// # Errors
/// For whoever called the tool: the provider isn't signed in, there's no such
/// model (with those there are) or no such effort.
pub fn asked(
    agent: Option<AgentKind>,
    model: Option<&str>,
    effort: Option<&str>,
    models: &[ModelOption],
    work: Use,
) -> Result<(AgentSpec, Option<String>), String> {
    let agent = agent.unwrap_or(AgentKind::Hub);
    known_effort(effort)?;
    let there = on(provider_of(agent), models);
    if there.is_empty() && (provider_of(agent).is_some() || model.is_some()) {
        return Err(match provider_of(agent) {
            Some(provider) => format!(
                "{} isn't signed in, so it has no models: leave agent and model out to use the default model, or have \
                 the user sign in under Settings › Models",
                provider.name()
            ),
            None => "No models are known yet: leave model out to use the default model, or try again later".to_owned(),
        });
    }
    let (spec, took) = match (nearest(agent, model, effort, models, work), model) {
        (Some((_, Took::Usual)) | None, Some(model)) => return Err(no_model(model, &there)),
        (Some(found), _) => found,
        (None, None) => return Err("No models are known yet: try again later".to_owned()),
    };
    let said = other_than_named(&spec, took, model, effort, models);
    Ok((spec, said))
}

/// [`asked`] of Claude Code or Codex themselves (`agent`), where they're
/// installed: a model is one of their own list (`models`), and none named is
/// their own default. Until they've listed any, what's named goes to them as it is.
///
/// # Errors
/// For whoever called the tool: there's no such model or no such effort.
pub fn asked_itself(
    agent: AgentKind,
    model: Option<&str>,
    effort: Option<&str>,
    models: &[ModelOption],
) -> Result<(AgentSpec, Option<String>), String> {
    known_effort(effort)?;
    let as_said = |model: Option<&str>| AgentSpec {
        kind: agent,
        model: model.map(str::to_owned),
        effort: effort.map(str::to_owned),
    };
    let model = model.map(str::trim).filter(|model| !model.is_empty());
    let Some(named) = model.filter(|_| !models.is_empty()) else { return Ok((as_said(model), None)) };
    let there: Vec<&ModelOption> = models.iter().collect();
    let (found, took) = called(named, &there).ok_or_else(|| no_model(named, &there))?;
    let spec = AgentSpec { effort: lowered(effort, found), ..as_said(Some(&found.id)) };
    let said = other_than_named(&spec, took, model, effort, models);
    Ok((spec, said))
}

fn known_effort(effort: Option<&str>) -> Result<(), String> {
    match effort.filter(|effort| !is_effort(effort)) {
        Some(effort) => Err(format!("There's no effort {effort}: use low, medium, high, xhigh or max")),
        None => Ok(()),
    }
}

fn no_model(model: &str, there: &[&ModelOption]) -> String {
    let names: Vec<&str> =
        there.iter().map(|option| option.id.split_once('/').map_or(option.id.as_str(), |(_, name)| name)).collect();
    format!("There's no model {model}: use one of {}", names.join(", "))
}

/// What to say when `spec` is another model or effort than the ones named.
fn other_than_named(
    spec: &AgentSpec,
    took: Took,
    model: Option<&str>,
    effort: Option<&str>,
    models: &[ModelOption],
) -> Option<String> {
    let name =
        |id: &str| models.iter().find(|option| option.id == id).map_or(id.to_owned(), |option| option.name.clone());
    let said = match (&spec.model, took) {
        (Some(id), Took::Family) => {
            Some(format!("There's no model {} now: this takes {} ({id})", model.unwrap_or_default(), name(id)))
        }
        _ => None,
    };
    let lower = spec.model.as_deref().zip(effort).filter(|(_, effort)| spec.effort.as_deref() != Some(*effort));
    let lower = lower.map(|(id, effort)| match &spec.effort {
        Some(taken) => format!("{} has no effort {effort}: this takes {taken}", name(id)),
        None => format!("{} takes no effort", name(id)),
    });
    let said: Vec<String> = said.into_iter().chain(lower).collect();
    (!said.is_empty()).then(|| said.join(". "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_MODELS: &str = "claude-code/";
    const ALL: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

    fn option(id: &str, name: &str, efforts: &[&str]) -> ModelOption {
        ModelOption {
            id: id.into(),
            model: Some(id.into()),
            name: name.into(),
            efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
            detail: None,
        }
    }

    #[test]
    fn the_newest_of_each_family_is_offered_first_and_the_default_by_its_own_name() {
        let names = |start: &str| {
            let own: Vec<ModelOption> = models().into_iter().filter(|model| model.id.starts_with(start)).collect();
            let (newest, older) = by_age(&own);
            let names = |models: Vec<ModelOption>| models.into_iter().map(|model| model.name).collect::<Vec<_>>();
            (names(newest), names(older))
        };
        let (newest, older) = names(CLAUDE_MODELS);
        assert_eq!(newest, ["Claude Opus 5.6", "Claude Fable 5.2", "Claude Sonnet 5.6", "Claude Haiku 5.5"]);
        assert_eq!(older.len(), 11);
        assert!(older.contains(&"Claude Haiku 4.5".to_owned()) && !older.iter().any(|name| name.contains("Default")));
        let (newest, older) = names("openai-codex/");
        assert_eq!(newest, ["GPT-6.2 Sol", "GPT-6.3 Astra", "GPT-6.1 Terra", "GPT-6 Luna"]);
        assert_eq!(older.len(), 7);
        // The default alone is still there, by the model it is.
        let (newest, older) = by_age(&[option("claude-code/default", "Default (Claude Opus 5.6)", &ALL)]);
        assert_eq!((newest[0].name.as_str(), older.len()), ("Claude Opus 5.6", 0));
        assert_eq!(by_age(&[]), (Vec::new(), Vec::new()));
        // Claude Code's own, whose newest go by their family alone.
        let own = [("opus", "claude-opus-5-6"), ("claude-opus-5", "claude-opus-5"), ("haiku", "claude-haiku-5-5")]
            .map(|(id, model)| ModelOption { model: Some(model.into()), ..option(id, id, &ALL) });
        let ids = |models: Vec<ModelOption>| models.into_iter().map(|model| model.id).collect::<Vec<_>>();
        let (newest, older) = by_age(&own);
        assert_eq!((ids(newest), ids(older)), (vec!["opus".into(), "haiku".into()], vec!["claude-opus-5".into()]));
    }

    /// What Hub listed on Dec 28, 2026 with both signed in.
    fn models() -> Vec<ModelOption> {
        let gpt = [
            "6.2-sol",
            "6.1-sol",
            "6-sol",
            "5.6-sol",
            "6.3-astra",
            "6.2-astra",
            "6.1-terra",
            "6-astra",
            "6-luna",
            "5.6-luna",
            "5.6-terra",
        ];
        let gpt = gpt.map(|name| {
            let (version, family) = name.split_once('-').unwrap();
            let family = format!("{}{}", family[..1].to_uppercase(), &family[1..]);
            option(&format!("openai-codex/gpt-{name}"), &format!("GPT-{version} {family}"), &ALL)
        });
        let claude = [
            ("default", "Default (Claude Opus 5.6)"),
            ("claude-opus-5-6", "Claude Opus 5.6"),
            ("claude-fable-5-2", "Claude Fable 5.2"),
            ("claude-sonnet-5-6", "Claude Sonnet 5.6"),
            ("claude-haiku-5-5", "Claude Haiku 5.5"),
            ("claude-opus-5-5", "Claude Opus 5.5"),
            ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
            ("claude-fable-5-1", "Claude Fable 5.1"),
            ("claude-haiku-4-5-20251001", "Claude Haiku 4.5"),
            ("claude-sonnet-5", "Claude Sonnet 5"),
            ("claude-opus-5", "Claude Opus 5"),
            ("claude-fable-5", "Claude Fable 5"),
            ("claude-opus-4-8", "Claude Opus 4.8"),
            ("claude-opus-4-7", "Claude Opus 4.7"),
            ("claude-opus-4-6", "Claude Opus 4.6"),
            ("claude-sonnet-4-6", "Claude Sonnet 4.6"),
        ];
        let claude = claude.map(|(id, name)| {
            let efforts: &[&str] = match id {
                "claude-haiku-4-5-20251001" => &ALL[..3],
                "claude-opus-4-6" | "claude-sonnet-4-6" => &["low", "medium", "high", "max"],
                _ => &ALL,
            };
            option(&format!("claude-code/{id}"), name, efforts)
        });
        gpt.into_iter().chain(claude).collect()
    }

    const TICKET: Use = Use::Ticket { strongest: false };
    const STRONGEST: Use = Use::Ticket { strongest: true };
    const CLAUDE: AgentKind = AgentKind::Claude;
    const CODEX: AgentKind = AgentKind::Codex;
    const HUB: AgentKind = AgentKind::Hub;

    /// The model without its provider's part, which `agent` must agree with.
    fn took(agent: AgentKind, model: Option<&str>, work: Use) -> Option<(String, Took)> {
        let (spec, took) = nearest(agent, model, None, &models(), work)?;
        assert_eq!((spec.kind, spec.effort), (HUB, None));
        let id = spec.model?;
        if let Some(provider) = provider_of(agent) {
            assert_eq!(HUB.plan(Some(&id)), Some(provider), "{agent:?} {model:?}");
        }
        Some((id.split_once('/')?.1.to_owned(), took))
    }

    #[test]
    fn every_model_the_old_agents_listed_has_one_on_hub() {
        // Claude Code's and Codex's own lists on Dec 28, 2026.
        for (agent, model, expected, how) in [
            (CLAUDE, "opus", "claude-opus-5-6", Took::Asked),
            (CLAUDE, "fable", "claude-fable-5-2", Took::Asked),
            (CLAUDE, "sonnet", "claude-sonnet-5-6", Took::Asked),
            (CLAUDE, "haiku", "claude-haiku-5-5", Took::Asked),
            (CLAUDE, "default", "default", Took::Asked),
            (CLAUDE, "claude-opus-5-5", "claude-opus-5-5", Took::Asked),
            (CLAUDE, "claude-haiku-4-5-20251001", "claude-haiku-4-5-20251001", Took::Asked),
            (CLAUDE, "claude-sonnet-5", "claude-sonnet-5", Took::Asked),
            (CLAUDE, "claude-opus-4-8", "claude-opus-4-8", Took::Asked),
            (CODEX, "gpt-6.3-astra", "gpt-6.3-astra", Took::Asked),
            (CODEX, "gpt-6.2-sol", "gpt-6.2-sol", Took::Asked),
            (CODEX, "gpt-6.1-terra", "gpt-6.1-terra", Took::Asked),
            (CODEX, "gpt-6-luna", "gpt-6-luna", Took::Asked),
            // Written another way.
            (HUB, "claude-code/claude-opus-5-6", "claude-opus-5-6", Took::Asked),
            (HUB, "openai-codex/gpt-6.2-sol", "gpt-6.2-sol", Took::Asked),
            (HUB, "gpt-6.2-sol", "gpt-6.2-sol", Took::Asked),
            (HUB, "GPT-6.2-Sol", "gpt-6.2-sol", Took::Asked),
            (HUB, "Claude Opus 5.6", "claude-opus-5-6", Took::Asked),
            (HUB, "opus 5.5", "claude-opus-5-5", Took::Asked),
            (HUB, "opus", "claude-opus-5-6", Took::Asked),
            (HUB, "sol", "gpt-6.2-sol", Took::Asked),
            // Gone since: the newest of its family.
            (CLAUDE, "claude-opus-4-1", "claude-opus-5-6", Took::Family),
            (CLAUDE, "sonnet[1m]", "claude-sonnet-5-6", Took::Family),
            (CODEX, "gpt-5-sol", "gpt-6.2-sol", Took::Family),
            (HUB, "claude-code/claude-haiku-3", "claude-haiku-5-5", Took::Family),
            // Of no family there is: its provider's usual.
            (CLAUDE, "claude-lyric-9", "claude-sonnet-5-6", Took::Usual),
            (CODEX, "o3", "gpt-6.2-sol", Took::Usual),
            (HUB, "openai-codex/o3", "gpt-6.2-sol", Took::Usual),
        ] {
            assert_eq!(took(agent, Some(model), TICKET), Some((expected.to_owned(), how)), "{agent:?} {model}");
        }
        // Of no provider: nothing to go by.
        assert_eq!(took(HUB, Some("gemini"), TICKET), None);
    }

    #[test]
    fn without_a_model_its_the_providers_usual_one_for_the_work() {
        for (agent, work, expected) in [
            (CLAUDE, TICKET, "claude-sonnet-5-6"),
            (CLAUDE, STRONGEST, "claude-fable-5-2"),
            (CLAUDE, Use::Chat, "default"),
            (CLAUDE, Use::Plan, "claude-opus-5-6"),
            (CODEX, TICKET, "gpt-6.2-sol"),
            (CODEX, STRONGEST, "gpt-6.3-astra"),
            (CODEX, Use::Chat, "gpt-6.2-sol"),
            (CODEX, Use::Plan, "gpt-6.2-sol"),
        ] {
            assert_eq!(took(agent, None, work), Some((expected.to_owned(), Took::Asked)), "{agent:?} {work:?}");
        }
        // Claude Code's own mix goes by the work.
        assert_eq!(took(CLAUDE, Some("opusplan"), Use::Plan).unwrap().0, "claude-opus-5-6");
        for work in [TICKET, Use::Chat] {
            assert_eq!(took(CLAUDE, Some("opusplan"), work).unwrap().0, "claude-sonnet-5-6");
        }
        // Hub without a model is the default model, whatever that is at the start.
        let (spec, _) = nearest(HUB, None, Some("high"), &[], TICKET).unwrap();
        assert_eq!(spec, AgentSpec { kind: HUB, model: None, effort: Some("high".into()) });
        // Nothing of a provider that's signed out.
        let gpt: Vec<_> = models().into_iter().filter(|model| model.id.starts_with("openai")).collect();
        assert_eq!(nearest(CLAUDE, None, None, &gpt, TICKET), None);
        assert_eq!(nearest(CLAUDE, Some("opus"), None, &gpt, TICKET), None);
    }

    #[test]
    fn an_effort_the_model_lacks_becomes_the_next_lower_one() {
        for (agent, model, effort, expected) in [
            (CLAUDE, "opus", None, None),
            (CLAUDE, "opus", Some("high"), Some("high")),
            (CODEX, "gpt-6.2-sol", Some("ultra"), Some("max")),
            (CODEX, "gpt-6.3-astra", Some("persistent"), Some("max")),
            (CLAUDE, "claude-haiku-4-5-20251001", Some("max"), Some("high")),
            (CLAUDE, "claude-opus-4-6", Some("xhigh"), Some("high")),
            (CODEX, "gpt-6.2-sol", Some("minimal"), Some("low")),
        ] {
            let (spec, _) = nearest(agent, Some(model), effort, &models(), TICKET).unwrap();
            assert_eq!(spec.effort.as_deref(), expected, "{model} {effort:?}");
        }
        let plain = [option("claude-code/claude-haiku-4", "Claude Haiku 4", &[])];
        assert_eq!(nearest(CLAUDE, Some("haiku"), Some("high"), &plain, TICKET).unwrap().0.effort, None);
    }

    #[test]
    fn work_from_before_keeps_its_provider_or_waits_for_its_sign_in() {
        let spec = |kind, model: Option<&str>, effort: Option<&str>| AgentSpec {
            kind,
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        };
        let ids = |agent, model, effort, models: &[ModelOption]| {
            let spec = moved(&spec(agent, model, effort), models, Use::Chat).unwrap();
            (spec.model, spec.effort)
        };
        let is = |model: &str, effort: Option<&str>| (Some(model.to_owned()), effort.map(str::to_owned));
        assert_eq!(ids(CLAUDE, None, None, &models()), is("claude-code/default", None));
        assert_eq!(
            ids(CODEX, Some("gpt-6.2-sol"), Some("ultra"), &models()),
            is("openai-codex/gpt-6.2-sol", Some("max"))
        );
        // A ticket that asks for the strongest gets its own provider's.
        let strongest = Use::Ticket { strongest: true };
        assert!(moved(&spec(CLAUDE, None, None), &models(), strongest).unwrap().model.unwrap().contains("fable"));
        assert!(moved(&spec(CODEX, None, None), &models(), strongest).unwrap().model.unwrap().contains("astra"));
        // Before Hub's models are known.
        assert_eq!(ids(CLAUDE, Some("opus"), Some("high"), &[]), is("claude-code/default", Some("high")));
        assert_eq!(ids(CLAUDE, Some("claude-opus-5-5"), None, &[]), is("claude-code/claude-opus-5-5", None));
        assert_eq!(ids(CODEX, Some("gpt-6.2-sol"), Some("ultra"), &[]), is("openai-codex/gpt-6.2-sol", Some("max")));
        assert_eq!(ids(CODEX, None, None, &[]), (None, None));
        // Signed out, it never goes to the other provider by itself.
        let gpt: Vec<_> = models().into_iter().filter(|model| model.id.starts_with("openai")).collect();
        let refused = moved(&spec(CLAUDE, Some("opus"), None), &gpt, Use::Chat).unwrap_err();
        assert!(refused.starts_with("Claude isn't signed in"), "{refused}");
    }

    #[test]
    fn an_installed_agents_name_is_the_agent_with_a_model_of_its_own() {
        let own = |id: &str, model: &str, name: &str| ModelOption {
            model: Some(model.to_owned()),
            ..option(id, name, &["low", "medium", "high"])
        };
        let claude = [
            own("opus", "claude-opus-5-6", "Opus 5.6"),
            own("sonnet", "claude-sonnet-5-6", "Sonnet 5.6"),
            own("claude-opus-5", "claude-opus-5", "Opus 5"),
        ];
        let ask = |model, effort| asked_itself(CLAUDE, model, effort, &claude);
        let is = |model: Option<&str>, effort: Option<&str>| AgentSpec {
            kind: CLAUDE,
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        };
        // No model is its own default, which Agent Hub doesn't pick.
        assert_eq!(ask(None, None).unwrap(), (is(None, None), None));
        assert_eq!(ask(None, Some("high")).unwrap(), (is(None, Some("high")), None));
        // However it's written, it's one of the agent's own list.
        for named in ["opus", "claude-opus-5-6", "claude-code/claude-opus-5-6", "Opus 5.6"] {
            assert_eq!(ask(Some(named), None).unwrap(), (is(Some("opus"), None), None), "{named}");
        }
        assert_eq!(ask(Some("claude-opus-5"), None).unwrap().0, is(Some("claude-opus-5"), None));
        assert_eq!(ask(Some("claude-opus-4-1"), None).unwrap().0, is(Some("opus"), None));
        let (spec, said) = ask(Some("claude-sonnet-4-1"), Some("max")).unwrap();
        assert_eq!(spec, is(Some("sonnet"), Some("high")));
        let said = said.unwrap();
        assert!(said.contains("There's no model claude-sonnet-4-1 now: this takes Sonnet 5.6"), "{said}");
        assert!(said.contains("Sonnet 5.6 has no effort max: this takes high"), "{said}");
        // Another's model isn't there, nor an effort nobody has.
        let refused = ask(Some("gpt-6.2-sol"), None).unwrap_err();
        assert_eq!(refused, "There's no model gpt-6.2-sol: use one of opus, sonnet, claude-opus-5");
        assert!(ask(None, Some("hihg")).unwrap_err().contains("no effort hihg"));
        // Before it has listed any, it's told what was said.
        let unlisted = asked_itself(CODEX, Some("gpt-6.2-sol"), Some("ultra"), &[]).unwrap();
        assert_eq!((unlisted.0.kind, unlisted.0.model.as_deref()), (CODEX, Some("gpt-6.2-sol")));
        assert_eq!((unlisted.0.effort.as_deref(), unlisted.1), (Some("ultra"), None));
    }

    #[test]
    fn a_tool_hears_of_another_model_and_of_one_there_isnt() {
        let ask = |agent, model, effort| asked(agent, model, effort, &models(), TICKET);
        let model = |said: Result<(AgentSpec, Option<String>), String>| {
            let (spec, note) = said.unwrap();
            (spec.model.unwrap(), note)
        };
        assert_eq!(model(ask(None, Some("opus"), None)), ("claude-code/claude-opus-5-6".to_owned(), None));
        let (id, note) = model(ask(Some(CODEX), Some("gpt-5-sol"), Some("high")));
        assert_eq!(id, "openai-codex/gpt-6.2-sol");
        assert_eq!(note.unwrap(), "There's no model gpt-5-sol now: this takes GPT-6.2 Sol (openai-codex/gpt-6.2-sol)");
        let (_, note) = model(ask(Some(CODEX), None, Some("ultra")));
        assert_eq!(note.unwrap(), "GPT-6.2 Sol has no effort ultra: this takes max");
        // An agent's name leaves out the other provider's models, a full id or short name says its own.
        let refused = ask(Some(CLAUDE), Some("gpt-6.2-sol"), None).unwrap_err();
        assert!(refused.starts_with("There's no model gpt-6.2-sol: use one of default, claude-opus-5-6,"), "{refused}");
        assert!(ask(None, Some("opuss"), None).unwrap_err().contains("gpt-6.2-sol"));
        assert!(ask(None, Some("opus"), Some("hihg")).unwrap_err().contains("no effort hihg"));
        // Signed out, or nothing known yet.
        assert!(asked(Some(CLAUDE), None, None, &[], TICKET).unwrap_err().starts_with("Claude isn't signed in"));
        assert!(asked(None, Some("opus"), None, &[], TICKET).unwrap_err().starts_with("No models are known yet"));
        assert!(asked(Some(HUB), None, None, &[], TICKET).is_ok());
    }
}
