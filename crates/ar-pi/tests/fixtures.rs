//! Replays turns recorded from the real helper through the adapter.

use ar_agents::{AgentKind, Event, Protocol as _};
use ar_pi::Pi;

/// What the adapter makes of the turn recorded in `name`.
fn events(name: &str) -> Vec<Event> {
    let path = format!("{}/tests/fixtures/1.11.0/{name}.jsonl", env!("CARGO_MANIFEST_DIR"));
    let mut pi = Pi::default();
    let decoded = std::fs::read_to_string(path).unwrap().lines().map(|line| pi.decode(line)).collect::<Vec<_>>();
    assert!(decoded.iter().all(|decoded| decoded.replies.is_empty()));
    decoded.into_iter().flat_map(|decoded| decoded.events).collect()
}

fn text(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(|event| if let Event::TextDelta(text) = event { Some(text.as_str()) } else { None })
        .collect()
}

#[test]
fn every_turn_starts_and_ends_once_and_says_nothing_after() {
    for (name, error) in [
        ("reply", None),
        ("think", None),
        ("bash", None),
        ("read", None),
        ("steer", None),
        ("recall", None),
        ("fail", Some("The fake model failed")),
        ("stop", Some("Stopped")),
    ] {
        let events = events(name);
        let started = events.iter().filter(|event| matches!(event, Event::Started { .. })).count();
        let finished = events.iter().filter(|event| matches!(event, Event::TurnFinished { .. })).count();
        assert_eq!((started, finished), (1, 1), "{name}");
        assert_eq!(events.last(), Some(&Event::TurnFinished { error: error.map(str::to_owned) }), "{name}");
    }
}

#[test]
fn a_reply_comes_with_the_models_and_the_context() {
    let events = events("reply");
    assert_eq!(text(&events), "OK: hello");
    assert!(events.iter().any(|event| matches!(event, Event::Models(models)
        if models[0].id == "fake/echo" && models[0].efforts == ["low", "medium", "high"])));
    assert!(events.contains(&Event::Settings { model: Some("fake/echo".into()), effort: Some("medium".into()) }));
    assert!(events.iter().any(|event| matches!(event, Event::ContextUsage(context) if context.max == 200_000)));
    assert!(events.iter().any(|event| matches!(event, Event::WorkUsage(usage)
        if usage.tokens.is_some_and(|tokens| tokens > 0) && usage.cost_usd_nanos.is_none())));
    let thinking = self::events("think");
    assert!(thinking.contains(&Event::ThinkingStarted));
    assert!(thinking.iter().any(|event| matches!(event, Event::ThinkingDelta(_))));
}

#[test]
fn its_tools_show_as_any_agents_do() {
    let call = |name: &str| {
        let events = events(name);
        let call =
            events.iter().find_map(|event| if let Event::ToolCall(call) = event { Some(call.clone()) } else { None });
        let call = call.expect("a tool call");
        let result = events.iter().find_map(|event| match event {
            Event::ToolResult { id, output, is_error } if *id == call.id => Some((output.clone(), *is_error)),
            _ => None,
        });
        ((call.label, call.kind, call.summary), result.expect("its result"))
    };
    assert_eq!(call("bash"), (("Bash".into(), ar_agents::ToolKind::Run, "echo hi".into()), ("hi\n".into(), false)));
    assert_eq!(
        call("read"),
        (("Read".into(), ar_agents::ToolKind::Read, "notes.txt".into()), ("a note\n".into(), false))
    );
    assert_eq!(call("stop").1, ("Command aborted".into(), true));
}

#[test]
fn a_message_sent_into_the_turn_is_taken_in_or_given_back() {
    assert!(events("steer").contains(&Event::Steered { id: "s1".into(), taken: true }));
    assert!(events("recall").contains(&Event::Steered { id: "s1".into(), taken: false }));
}

#[test]
fn every_entry_is_passed_on_in_the_format_stored_ones_are_in() {
    for name in ["reply", "think", "bash", "read", "steer", "recall", "fail", "stop"] {
        let events = events(name);
        let entries: Vec<_> = events
            .iter()
            .filter_map(|event| if let Event::ContextEntry(entry) = event { Some(entry) } else { None })
            .collect();
        // A new format needs a data migration of the entries stored in the old: see `ENTRY_FORMAT`.
        assert!(entries.iter().all(|entry| entry.format == ar_pi::ENTRY_FORMAT), "{name}");
        assert_eq!(entries[0].parent, None, "{name}");
        assert!(entries.windows(2).all(|pair| pair[1].parent.as_ref() == Some(&pair[0].id)), "{name}");
        let prompts = entries.iter().filter(|entry| entry.prompt).count();
        assert_eq!(prompts, if name == "steer" { 2 } else { 1 }, "{name}");
    }
}

#[test]
fn the_fixtures_are_the_bundled_pis() {
    let package = concat!(env!("CARGO_MANIFEST_DIR"), "/../../helper/package.json");
    let package: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(package).unwrap()).unwrap();
    assert_eq!(package["dependencies"]["@earendil-works/pi-coding-agent"], "1.11.0");
    assert_eq!(AgentKind::Hub.id(), "hub");
}
