use super::*;
use ar_agents::usage::Limited;

const NOW: i64 = 1_000_000;
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

fn window(id: &str, label: &str, used: f64, resets_in: i64) -> UsageWindow {
    UsageWindow { id: id.into(), label: label.into(), used_percent: used, resets_at: Some(NOW + resets_in) }
}

/// `provider`'s plan with its 5-hour window at `short` percent, resetting in 2 hours.
fn usage(provider: Provider, short: f64) -> UsageStatus {
    let (short_id, weekly_id) = match provider {
        Provider::Claude => ("five_hour", "seven_day"),
        Provider::ChatGpt => ("primary", "secondary"),
    };
    let mut usage = UsageStatus::new(provider);
    usage.windows = vec![window(short_id, "5-hour", short, 2 * HOUR), window(weekly_id, "Weekly", 10.0, 3 * DAY)];
    usage.read_at = NOW;
    usage
}

fn vendor(agent: AgentKind, usage: UsageStatus) -> Vendor {
    Vendor { agent, model: None, provider: usage.provider, usage: Some(usage) }
}

fn limited(mut usage: UsageStatus, until: Option<i64>) -> UsageStatus {
    // Its 5-hour window is used up, and resets as the limit ends.
    usage.windows[0].used_percent = 100.0;
    usage.windows[0].resets_at = until;
    usage.limited = Some(Limited { until, reason: None });
    usage
}

fn clock(at: i64) -> String {
    format!("+{}m", (at - NOW) / 60)
}

#[test]
fn a_limit_names_its_plan() {
    let text = |usage: &UsageStatus| Limit::of(usage, NOW).map(|limit| limit.text(clock));
    let claude = limited(usage(Provider::Claude, 0.0), Some(NOW + HOUR));
    assert_eq!(text(&claude).unwrap(), "Claude hit its 5-hour limit (resets +60m)");
    let chatgpt = limited(usage(Provider::ChatGpt, 0.0), Some(NOW + HOUR));
    assert_eq!(text(&chatgpt).unwrap(), "ChatGPT hit its 5-hour limit (resets +60m)");
    assert_eq!(text(&usage(Provider::ChatGpt, 99.0)), None);
}

#[test]
fn an_agent_on_the_other_plan_is_offered_when_it_has_room() {
    let claude = vendor(AgentKind::Claude, limited(usage(Provider::Claude, 0.0), Some(NOW + HOUR)));
    let offered = |other: UsageStatus| {
        let vendors = [claude.clone(), vendor(AgentKind::Codex, other)];
        offer(AgentKind::Claude, Provider::Claude, &vendors, NOW).map(|vendor| vendor.agent)
    };
    assert_eq!(offer(AgentKind::Claude, Provider::Claude, std::slice::from_ref(&claude), NOW), None);
    assert_eq!(offered(usage(Provider::ChatGpt, 84.0)), Some(AgentKind::Codex));
    assert_eq!(offered(usage(Provider::ChatGpt, 85.0)), None);
    assert_eq!(offered(limited(usage(Provider::ChatGpt, 0.0), None)), None);

    let mut scoped = usage(Provider::ChatGpt, 84.0);
    scoped.windows.push(window("model:astra", "Astra", 100.0, DAY));
    assert_eq!(offered(scoped), Some(AgentKind::Codex));
}

#[test]
fn hub_goes_on_on_the_other_plan_and_never_on_the_limited_one() {
    let hub =
        |provider, model: &str| Vendor { model: Some(model.into()), ..vendor(AgentKind::Hub, usage(provider, 10.0)) };
    let vendors = [
        vendor(AgentKind::Claude, usage(Provider::Claude, 10.0)),
        vendor(AgentKind::Codex, usage(Provider::ChatGpt, 10.0)),
        hub(Provider::Claude, "claude-code/default"),
        hub(Provider::ChatGpt, "openai-codex/gpt"),
    ];
    let offered = |from, limited| offer(from, limited, &vendors, NOW).map(|to| (to.agent, to.model.as_deref()));
    // A Hub thread stays on Hub, which keeps its conversation.
    assert_eq!(offered(AgentKind::Hub, Provider::ChatGpt), Some((AgentKind::Hub, Some("claude-code/default"))));
    assert_eq!(offered(AgentKind::Hub, Provider::Claude), Some((AgentKind::Hub, Some("openai-codex/gpt"))));
    assert_eq!(offered(AgentKind::Codex, Provider::ChatGpt), Some((AgentKind::Claude, None)));
    // The same plan under another agent is no way on.
    let same = [vendors[1].clone(), vendors[3].clone()];
    assert_eq!(offer(AgentKind::Hub, Provider::ChatGpt, &same, NOW), None);
}
