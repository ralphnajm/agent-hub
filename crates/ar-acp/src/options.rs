//! A session's settings as ACP has them: a list of options, each with an id
//! and values of the agent's own. The ones the app sets are found by their
//! category, since the ids differ (effort is `effort` on Claude Code and
//! `reasoning_effort` on Codex).

use std::collections::HashMap;

use agent_client_protocol_schema::v2::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory as Category, SessionConfigSelect,
    SessionConfigSelectOption, SessionConfigSelectOptions,
};
use ar_agents::{Event, ModelOption, PermissionMode};

/// The value of an option that leaves the choice to the agent.
const DEFAULT: &str = "default";

/// The names agents give a mode, the first one offered being meant.
fn mode_names(mode: PermissionMode) -> &'static [&'static str] {
    match mode {
        PermissionMode::Auto => &["auto", "agent"],
        PermissionMode::FullAccess => &["bypassPermissions", "agent-full-access"],
    }
}

/// The `name` of the model `id` as Codex itself has it, which its ACP adapter shortens:
/// `GPT-6.2-Sol` for `6.2 Sol`. Any other as it is.
fn full_name(id: &str, name: &str) -> String {
    let shortened = id.starts_with("gpt-") && name.starts_with(|first: char| first.is_ascii_digit());
    if shortened { format!("GPT-{}", name.replace(' ', "-")) } else { name.to_owned() }
}

/// The session's options as the agent last said them.
#[derive(Debug, Default)]
pub struct Config {
    options: Vec<SessionConfigOption>,
    /// The effort levels each model was seen to take: the agent says only the current one's.
    efforts: HashMap<String, Vec<String>>,
}

impl Config {
    /// With what's known of the agent's `models` from before.
    pub fn new(models: &[ModelOption]) -> Self {
        let efforts = models.iter().map(|model| (model.id.clone(), model.efforts.clone())).collect();
        Self { options: Vec::new(), efforts }
    }

    /// Takes in `options`, which are always all of them.
    pub fn read(&mut self, options: Vec<SessionConfigOption>) {
        self.options = options;
        if let Some(model) = self.current(&Category::Model) {
            self.efforts.insert(model, self.levels());
        }
    }

    fn select(&self, category: &Category) -> Option<(&SessionConfigOption, &SessionConfigSelect)> {
        self.options.iter().filter(|option| option.category.as_ref() == Some(category)).find_map(|option| match &option
            .kind
        {
            SessionConfigKind::Select(select) => Some((option, select)),
            _ => None,
        })
    }

    fn current(&self, category: &Category) -> Option<String> {
        self.select(category).map(|(_, select)| select.current_value.0.to_string())
    }

    fn values(&self, category: &Category) -> Vec<&SessionConfigSelectOption> {
        let Some((_, select)) = self.select(category) else { return Vec::new() };
        match &select.options {
            SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect(),
            SessionConfigSelectOptions::Grouped(groups) => groups.iter().flat_map(|group| &group.options).collect(),
            _ => Vec::new(),
        }
    }

    /// The current model's effort levels, lowest first.
    fn levels(&self) -> Vec<String> {
        let levels = self.values(&Category::ThoughtLevel).into_iter().map(|level| level.value.0.to_string());
        levels.filter(|level| level != DEFAULT).collect()
    }

    /// What to set for the model `id`: the option and its value. One the
    /// agent doesn't list is passed on, for it to take or refuse: another
    /// model in its place would go unnoticed.
    pub fn model(&self, id: &str) -> Option<(String, String)> {
        self.select(&Category::Model).map(|(option, _)| (option.config_id.0.to_string(), id.to_owned()))
    }

    /// What to set for `effort`, when the model takes it.
    pub fn effort(&self, effort: &str) -> Option<(String, String)> {
        self.offered(&Category::ThoughtLevel, &[effort])
    }

    /// What to set for `mode`, when the agent has it.
    pub fn mode(&self, mode: PermissionMode) -> Option<(String, String)> {
        self.offered(&Category::Mode, mode_names(mode))
    }

    /// The option of `category` with the first of `values` it offers.
    fn offered(&self, category: &Category, values: &[&str]) -> Option<(String, String)> {
        let (option, _) = self.select(category)?;
        let offered = self.values(category);
        let value = values.iter().find(|value| offered.iter().any(|option| *option.value.0 == ***value))?;
        Some((option.config_id.0.to_string(), (*value).to_owned()))
    }

    /// Whether `option` already has `value`.
    pub fn has(&self, option: &str, value: &str) -> bool {
        self.options.iter().any(|known| {
            *known.config_id.0 == *option
                && matches!(&known.kind, SessionConfigKind::Select(select) if *select.current_value.0 == *value)
        })
    }

    /// The model in use.
    pub fn current_model(&self) -> Option<String> {
        self.current(&Category::Model)
    }

    /// The options as the app follows them.
    pub fn events(&self) -> Vec<Event> {
        let levels = self.levels();
        let models = self.values(&Category::Model).into_iter().map(|model| {
            let id = model.value.0.to_string();
            ModelOption {
                name: full_name(&id, &model.name),
                model: Some(id.clone()),
                // Unless they're known, the current one's levels stand in for its own.
                efforts: self.efforts.get(&id).unwrap_or(&levels).clone(),
                id,
                detail: None,
            }
        });
        let mode = self.current(&Category::Mode).and_then(|current| {
            PermissionMode::ALL.into_iter().find(|mode| mode_names(*mode).contains(&current.as_str()))
        });
        let mut events = vec![
            Event::Models(models.collect()),
            Event::Settings {
                model: self.current_model(),
                effort: self.current(&Category::ThoughtLevel).filter(|effort| effort != DEFAULT),
            },
        ];
        events.extend(mode.map(Event::PermissionMode));
        events
    }
}
