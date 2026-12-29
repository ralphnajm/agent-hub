//! Fetching a repo's remotes, in the header over its commit graph: when they were last
//! fetched or why they couldn't be, and the button that fetches them. While
//! the graph is on screen and the window is in use, they're fetched by
//! themselves too. It asks the `git_fetch` connector (`ar_store::git_fetch`)
//! and shows what it says.

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _};

use super::repo_graph::RepoGraph;
use crate::clock::now;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::Actor;
use ar_data::app_usage::{Command, How};
use ar_repo::fetch::Tracking;
use ar_repo::refs::{Refs, Remote};
use ar_store::git_fetch::{FetchAction, Fetches, fetchable};
use ar_store::threads::relative_time;

/// How the remotes of a repo stand, to show.
#[derive(Debug, PartialEq, Eq)]
struct Standing {
    text: String,
    /// Of each remote, where there are several.
    detail: String,
    failed: bool,
    fetching: bool,
    /// Whether there's one to fetch.
    can: bool,
}

/// Why `remote` can't be fetched.
fn refused(remote: &Remote) -> Option<(String, String)> {
    let name = &remote.name;
    match remote.tracking {
        Tracking::Branches => None,
        Tracking::Mirror => Some((
            format!("{name} is a mirror"),
            format!("{name} is a mirror: fetching it would overwrite local branches"),
        )),
        Tracking::None => {
            let why = format!("{name} doesn't track branches");
            Some((why.clone(), why))
        }
    }
}

fn age(at: Option<i64>, now: i64) -> String {
    match at.map(|at| relative_time(now, at)).as_deref() {
        None => "Not fetched yet".to_owned(),
        Some("now") => "Fetched just now".to_owned(),
        Some(age) => format!("Fetched {age} ago"),
    }
}

/// How the remotes of `refs` stand at `now`: the first that failed, or else the one fetched
/// longest ago. None without a remote.
fn standing(refs: &Refs, fetches: &Fetches, now: i64) -> Option<Standing> {
    let remotes: Vec<&Remote> = refs.remotes.iter().filter(|remote| remote.url.is_some()).collect();
    let first = *remotes.first()?;
    let fetching = !fetches.waiting.is_empty();
    let error = fetchable(refs).find_map(|remote| fetches.error(&remote.name));
    let oldest = fetchable(refs).map(|remote| fetches.fetched_at(remote)).min();
    let of = |remote: &Remote| {
        if let Some((_, why)) = refused(remote) {
            return why;
        }
        let last = age(fetches.fetched_at(remote), now);
        fetches.error(&remote.name).map_or_else(|| last.clone(), |error| format!("{error} · {last}"))
    };
    let detail = if remotes.len() == 1 {
        of(first)
    } else {
        remotes.iter().map(|remote| format!("{}: {}", remote.name, of(remote))).collect::<Vec<_>>().join("\n")
    };
    let text = if fetching {
        "Fetching…".to_owned()
    } else if let Some(error) = error {
        error.to_owned()
    } else if let Some(oldest) = oldest {
        age(oldest, now)
    } else {
        refused(first).map_or_default(|(short, _)| short)
    };
    Some(Standing { text, detail, failed: !fetching && error.is_some(), fetching, can: oldest.is_some() })
}

impl RepoGraph {
    /// Fetches the remotes last fetched a while ago, while the window is in use. The graph draws
    /// only on screen, so this is asked only then.
    pub(super) fn fetch_due(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !window.is_window_active() || self.asked_fetch_at.is_some_and(|at| now() - at < 2) {
            return;
        }
        if self.refs(cx).is_none_or(|refs| self.fetches(cx).due(refs, now()).is_empty()) {
            return;
        }
        self.asked_fetch_at = Some(now());
        crate::data::apply(Actor::App, FetchAction::AskDue { root: self.root.clone() }, cx);
    }

    /// When the remotes were fetched, and the button that fetches them; nothing without a remote.
    pub(super) fn render_fetch(&self, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let shown = standing(self.refs(cx)?, self.fetches(cx), now())?;
        let theme = cx.theme();
        let (text, detail) = (SharedString::from(shown.text), SharedString::from(shown.detail));
        let state = div()
            .id("fetch-state")
            .role(gpui::Role::Status)
            .aria_label(text.clone())
            .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            .min_w_0()
            .truncate()
            .text(Text::Xs, cx)
            .text_color(if shown.failed { theme.warning } else { theme.muted_foreground })
            .child(text);
        let button = Button::new("fetch")
            .icon(icon(IconName::RefreshCw, IconSize::Sm))
            .ghost()
            .small()
            .accessibility_label("Fetch")
            .when(shown.can, |button| button.tooltip("Fetch"))
            .loading(shown.fetching)
            .disabled(!shown.can)
            .on_click(cx.listener(|this, _, _, cx| {
                crate::app_usage::ran(Command::Fetch, How::Button);
                crate::data::apply(Actor::Operator, FetchAction::Ask { root: this.root.clone() }, cx);
            }));
        Some(vec![state.into_any_element(), div().flex_none().child(button).into_any_element()])
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use ar_store::git_fetch::RemoteFetch;

    #[test]
    fn the_remotes_stand_as_the_one_that_failed_or_the_oldest() {
        let remote = |name: &str, tracking| Remote { tracking, ..Remote::new(name, Some("/srv/demo".into())) };
        let refs = |remotes| Refs { remotes, ..Refs::default() };
        let last = |remote: &str, fetched_at, error: Option<&str>| {
            let error = error.map(str::to_owned);
            let gone = BTreeMap::new();
            (remote.to_owned(), RemoteFetch { root: "/w".into(), remote: remote.into(), fetched_at, error, gone })
        };
        let text = |refs: &Refs, fetches: &Fetches| standing(refs, fetches, 10_000).unwrap().text;

        assert_eq!(standing(&refs(vec![]), &Fetches::default(), 10_000), None);
        let one = refs(vec![remote("origin", Tracking::Branches)]);
        assert_eq!(text(&one, &Fetches::default()), "Not fetched yet");
        let two = refs(vec![remote("fork", Tracking::Branches), remote("origin", Tracking::Branches)]);
        let ago = [last("fork", Some(9_990), None), last("origin", Some(9_760), None)];
        let mut fetches = Fetches { last: ago.into(), ..Fetches::default() };
        let shown = standing(&two, &fetches, 10_000).unwrap();
        assert_eq!(shown.text, "Fetched 4m ago");
        assert_eq!(shown.detail, "fork: Fetched just now\norigin: Fetched 4m ago");
        fetches.last.extend([last("fork", None, Some("Couldn't reach fork"))]);
        let shown = standing(&two, &fetches, 10_000).unwrap();
        assert!(shown.failed && shown.can);
        assert_eq!(shown.text, "Couldn't reach fork");
        fetches.waiting.insert("fork".into());
        let shown = standing(&two, &fetches, 10_000).unwrap();
        assert!(shown.fetching && !shown.failed);

        let mirror = refs(vec![remote("copy", Tracking::Mirror)]);
        let shown = standing(&mirror, &Fetches::default(), 10_000).unwrap();
        assert!(!shown.can && shown.detail.contains("overwrite local branches"));
        assert_eq!(shown.text, "copy is a mirror");
    }
}
