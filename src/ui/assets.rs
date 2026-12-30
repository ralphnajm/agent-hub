//! The images the app draws: its icons ([`crate::ui::icons`]), the app's own
//! mark, and the logos of the agents (from Simple Icons, CC0), drawn in the
//! theme's colors.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

use ar_agents::{AgentKind, Provider};

use crate::ui::icons;

/// The app's mark: an A of three connected nodes, one color. Swap the file to
/// change it; the window and app icons in `data/icons` draw the same shape.
const APP_MARK: (&str, &[u8]) = ("icons/app/mark.svg", include_bytes!("../../assets/icons/app/mark.svg"));

const AGENT_LOGOS: [(&str, &[u8]); 3] = [
    ("icons/agents/claude.svg", include_bytes!("../../assets/icons/agents/claude.svg")),
    ("icons/agents/codex.svg", include_bytes!("../../assets/icons/agents/codex.svg")),
    // Agent Hub's own agent wears the app's mark.
    ("icons/agents/hub.svg", APP_MARK.1),
];

/// The hosts' logos (Simple Icons, CC0), one color, drawn in the theme's colors.
const HOST_LOGOS: [(&str, &[u8]); 2] = [
    ("icons/hosts/linear.svg", include_bytes!("../../assets/icons/hosts/linear.svg")),
    ("icons/hosts/github.svg", include_bytes!("../../assets/icons/hosts/github.svg")),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == APP_MARK.0 {
            return Ok(Some(Cow::Borrowed(APP_MARK.1)));
        }
        if let Some((_, bytes)) = AGENT_LOGOS.iter().find(|(logo, _)| *logo == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some((_, bytes)) = HOST_LOGOS.iter().find(|(logo, _)| *logo == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        Ok(icons::load(path).map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths: Vec<SharedString> =
            icons::paths().filter(|icon| icon.starts_with(path)).map(Into::into).collect();
        paths.extend(APP_MARK.0.starts_with(path).then(|| APP_MARK.0.into()));
        paths.extend(AGENT_LOGOS.iter().filter(|(logo, _)| logo.starts_with(path)).map(|(logo, _)| (*logo).into()));
        paths.extend(HOST_LOGOS.iter().filter(|(logo, _)| logo.starts_with(path)).map(|(logo, _)| (*logo).into()));
        Ok(paths)
    }
}

/// The app's mark, in the text color.
pub fn app_mark() -> gpui_component::Icon {
    gpui_component::Icon::empty().path(APP_MARK.0)
}

/// The color of the agent's logo, when its brand has one; otherwise the logo
/// takes the text color.
pub fn agent_color(kind: AgentKind) -> Option<gpui::Hsla> {
    match kind {
        // Claude's terracotta.
        AgentKind::Claude => Some(gpui::rgb(0xD9_77_57).into()),
        AgentKind::Codex | AgentKind::Hub => None,
    }
}

/// The agent's logo, in its brand's color.
pub fn agent_icon(kind: AgentKind) -> gpui_component::Icon {
    let icon = gpui_component::Icon::empty().path(agent_logo(kind));
    match agent_color(kind) {
        Some(color) => gpui::Styled::text_color(icon, color),
        None => icon,
    }
}

/// The provider's logo, in its brand's color.
pub fn provider_icon(provider: Provider) -> gpui_component::Icon {
    agent_icon(match provider {
        Provider::Claude => AgentKind::Claude,
        // OpenAI's mark, which is Codex's too.
        Provider::ChatGpt => AgentKind::Codex,
    })
}

/// The host's logo, in the text color (the caller mutes or tints it).
pub fn host_icon(host: ar_tasks::Host) -> gpui_component::Icon {
    gpui_component::Icon::empty().path(match host {
        ar_tasks::Host::Linear => HOST_LOGOS[0].0,
        ar_tasks::Host::Github => HOST_LOGOS[1].0,
    })
}

/// The path of the agent's logo, for `Icon::path`.
pub fn agent_logo(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => AGENT_LOGOS[0].0,
        AgentKind::Codex => AGENT_LOGOS[1].0,
        AgentKind::Hub => AGENT_LOGOS[2].0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_agent_has_a_logo_and_icons_load() {
        for kind in AgentKind::ALL {
            assert!(matches!(Assets.load(agent_logo(kind)), Ok(Some(bytes)) if bytes.starts_with(b"<svg")));
        }
        assert!(matches!(Assets.load(APP_MARK.0), Ok(Some(bytes)) if bytes.starts_with(b"<svg")));
        // The app's icons, and those gpui-component's widgets ask for.
        assert!(matches!(Assets.load("icons/phosphor/git-branch.svg"), Ok(Some(_))));
        assert!(matches!(Assets.load("icons/chevron-down.svg"), Ok(Some(_))));
    }
}
