//! The adapter against real `codex app-server` output, recorded from the
//! version each fixture folder is named after (personal data removed, see
//! `tests/fixtures/README.md`).

use std::path::PathBuf;

use ar_agents::usage::{ResetRequest, UsageStatus, UsageUpdate};
use ar_agents::{Adapter as _, Capabilities, Event, PermissionRequest, Protocol as _, Source, ToolKind};
use ar_codex::{Codex, CodexAdapter};
use serde_json::Value;

const VERSION: &str = "0.172.0";

fn lines(name: &str) -> Vec<String> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(VERSION).join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path).unwrap().lines().map(str::to_owned).collect()
}

/// The events a session's lines decode to, and the lines the adapter wrote
/// back, after its own handshake and first message.
fn decode(name: &str) -> (Codex, Vec<Event>, Vec<String>) {
    let mut codex = Codex::default();
    let mut replies = codex.handshake();
    replies.extend(codex.user_message("hi", &[]));
    let mut events = Vec::new();
    for line in lines(name) {
        let decoded = codex.decode(&line);
        events.extend(decoded.events);
        replies.extend(decoded.replies);
    }
    (codex, events, replies)
}

fn method(line: &str) -> Option<String> {
    serde_json::from_str::<Value>(line).ok()?.get("method")?.as_str().map(str::to_owned)
}

#[test]
fn every_recorded_line_is_a_message() {
    for name in
        ["reply", "turn", "approval", "edit", "interrupt", "resume", "mcp", "capabilities", "limit", "rate-limits"]
    {
        for (number, line) in lines(name).iter().enumerate() {
            assert!(serde_json::from_str::<ar_codex::wire::Line>(line).is_ok(), "{name}.jsonl:{}", number + 1);
        }
    }
}

#[test]
fn a_reply_opens_a_thread_streams_and_ends_its_turn() {
    let (_, events, replies) = decode("reply");
    // The handshake goes on to the models, the thread and what it offers, and the waiting message becomes a turn.
    let methods: Vec<String> = replies.iter().filter_map(|line| method(line)).collect();
    assert_eq!(methods, ["initialize", "initialized", "model/list", "thread/start", "skills/list", "turn/start"]);
    let models = events.iter().find_map(|event| match event {
        Event::Models(models) => Some(models.clone()),
        _ => None,
    });
    assert!(models.is_some_and(|models| models.iter().any(|model| model.efforts.contains(&"high".to_owned()))));
    assert!(events.iter().any(|event| matches!(event, Event::Started { id, folder: Some(_), .. } if !id.is_empty())));
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            Event::TextDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text.trim(), "OK");
    assert!(events.iter().any(|event| matches!(event, Event::ContextUsage(usage) if usage.max > 0 && usage.used > 0)));
    assert_eq!(events.last(), Some(&Event::TurnFinished { error: None }));
}

#[test]
fn commands_edits_and_plans_show_as_calls_diffs_and_steps() {
    let (_, events, _) = decode("turn");
    let calls: Vec<&ar_agents::ToolCall> = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolCall(call) => Some(call),
            _ => None,
        })
        .collect();
    let shell = calls.iter().find(|call| call.kind == ToolKind::Run).expect("a command");
    assert!(!shell.summary.starts_with("/bin/bash"), "{}", shell.summary);
    let edit = calls.iter().find(|call| call.kind == ToolKind::Edit).expect("an edit");
    let edits = CodexAdapter.edits(&edit.name, &edit.input);
    assert!(edits.iter().any(|edit| edit.old.contains("hello") && edit.new.contains("\"hi\"")), "{edits:?}");
    // Codex planned with Agent Hub's own tool, through the app's MCP server.
    assert!(calls.iter().any(|call| call.server.as_deref() == Some("agent-hub") && call.label == "set_plan"));
    // A command that failed shows it.
    assert!(events.iter().any(|event| matches!(event, Event::ToolResult { is_error: true, .. })));
}

#[test]
fn approvals_ask_the_user_and_carry_codexs_rule() {
    let (mut codex, events, _) = decode("approval");
    let asked: PermissionRequest = events
        .iter()
        .find_map(|event| match event {
            Event::PermissionRequest(request) => Some(request.clone()),
            _ => None,
        })
        .expect("an approval");
    assert_eq!(
        (asked.tool.as_str(), asked.kind, asked.summary.as_str()),
        ("Shell", ToolKind::Run, "echo hi > probe.txt")
    );
    let always = asked.always.as_deref().expect("Codex's suggested rule");
    assert_eq!(always.content.as_deref(), Some("echo hi > probe.txt"));
    let reply: Value = serde_json::from_str(&codex.answer(&asked, true)[0]).unwrap();
    assert_eq!((reply["id"].as_u64(), reply["result"]["decision"].as_str()), (Some(0), Some("accept")));
    // An answered request isn't answered twice.
    assert_eq!(codex.answer(&asked, false), Vec::<String>::new());

    let (_, events, _) = decode("edit");
    assert!(events.iter().any(|event| matches!(event, Event::PermissionRequest(request) if request.tool == "Edit")));
}

#[test]
fn an_interrupted_turn_ends_with_its_reason() {
    let (mut codex, events, _) = decode("interrupt");
    assert!(events.contains(&Event::TurnFinished { error: Some("Interrupted".into()) }));
    // Once the turn is over there's nothing to interrupt.
    assert_eq!(codex.interrupt(), Vec::<String>::new());
}

#[test]
fn a_resumed_thread_remembers_the_conversation() {
    let (_, events, _) = decode("resume");
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            Event::TextDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("Reply with just: OK"), "{text}");
}

#[test]
fn mcp_tools_show_their_server() {
    let (_, events, _) = decode("mcp");
    let call = events.iter().find_map(|event| match event {
        Event::ToolCall(call) if call.server.is_some() => Some(call.clone()),
        _ => None,
    });
    let call = call.expect("an MCP call");
    assert_eq!(
        (call.label.as_str(), call.server.as_deref(), call.name.as_str()),
        ("echo", Some("demo"), "mcp__demo__echo")
    );
    assert!(
        events.iter().any(|event| matches!(event, Event::ToolResult { output, is_error: false, .. } if output == "hi"))
    );
}

#[test]
fn skills_show_in_the_picker() {
    let (mut codex, events, _) = decode("capabilities");
    let offered: Capabilities = events
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Capabilities(capabilities) => Some(capabilities.clone()),
            _ => None,
        })
        .expect("capabilities");
    // The project's skill shows once though Codex found it in two folders.
    let tidy: Vec<_> = offered.commands.iter().filter(|command| command.name == "tidy").collect();
    assert_eq!(tidy.len(), 1);
    assert!(tidy[0].skill && tidy[0].source == Source::Project);
    assert!(offered.commands.iter().any(|command| command.source == Source::Builtin));
    // A message starting with a skill's /name hands Codex the skill.
    let turn: Value = serde_json::from_str(&codex.user_message("/tidy the README", &[])[0]).unwrap();
    let input = &turn["params"]["input"];
    assert_eq!((input[0]["type"].as_str(), input[0]["name"].as_str()), (Some("skill"), Some("tidy")));
    assert_eq!(input[1]["type"].as_str(), Some("text"));
}

fn usage_updates(events: &[Event]) -> Vec<UsageUpdate> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Usage(update) => Some(update.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_probe_reads_the_accounts_windows() {
    let mut probe = ar_codex::usage::UsageProbe::default();
    let mut replies = probe.handshake();
    let mut events = Vec::new();
    for line in lines("rate-limits") {
        let decoded = probe.decode(&line);
        replies.extend(decoded.replies);
        events.extend(decoded.events);
    }
    let methods: Vec<String> = replies.iter().filter_map(|line| method(line)).collect();
    assert_eq!(methods, ["initialize", "initialized", "account/rateLimits/read"]);
    let [update] = usage_updates(&events).try_into().unwrap();
    assert!(update.complete);
    assert_eq!(update.plan.as_deref(), Some("team"));
    let used: Vec<(&str, &str, f64, Option<i64>)> = update
        .windows
        .iter()
        .map(|window| (window.id.as_str(), window.label.as_str(), window.used_percent, window.resets_at))
        .collect();
    assert_eq!(
        used,
        [("primary", "5-hour", 100.0, Some(1_796_132_308)), ("secondary", "Weekly", 26.0, Some(1_796_135_555))]
    );
    // Ordinary usage isn't allowed and there are no credits: limited until the full window resets.
    assert_eq!(update.limited, Some(true));
    let status = UsageStatus::from_update(ar_agents::Provider::ChatGpt, update, 1_796_131_652);
    assert_eq!(status.limited_until(1_796_131_652), Some(1_796_132_308));
}

const CREDITS_ERROR: &str =
    "Your workspace is out of credits. Ask your workspace owner to refill in order to continue.";

fn workspace_credit_refusal(primary: f64, secondary: f64, full: Option<(&str, i64)>) {
    let (mut codex, events, replies) = decode("limit");
    assert!(!events.iter().any(|event| matches!(event, Event::TurnFinished { .. })));
    let request: Value = serde_json::from_str(replies.last().unwrap()).unwrap();
    assert_eq!(request["method"], "account/rateLimits/read");

    let now = i64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()).unwrap();
    let reply = serde_json::json!({"id": request["id"], "result": {
        "ordinaryUsageAllowed": false,
        "rateLimits": {
            "limitId": "codex",
            "planType": "team",
            "rateLimitReachedType": "workspace_member_credits_depleted",
            "primary": {"usedPercent": primary, "windowDurationMins": 300, "resetsAt": now + 3600},
            "secondary": {"usedPercent": secondary, "windowDurationMins": 10080, "resetsAt": now + 86400}
        }
    }});
    let decoded = codex.decode(&reply.to_string());
    let [Event::Usage(update), Event::TurnFinished { error: Some(error) }] = decoded.events.as_slice() else {
        panic!("expected usage before the failed turn: {:?}", decoded.events);
    };
    let reset = full.map(|(_, offset)| now + offset);
    let status = UsageStatus::from_update(ar_agents::Provider::ChatGpt, update.clone(), now);
    assert!(status.is_limited(now));
    assert_eq!(update.limited_until, reset);
    assert_eq!(status.limited_until(now), reset);
    assert_eq!(status.limited.unwrap().reason.as_deref(), Some(error.as_str()));
    if let Some((label, offset)) = full {
        let clock = ar_agents::usage::clock_time(now + offset, now);
        assert_eq!(error, &format!("ChatGPT hit its {label} limit (resets {clock})"));
    } else {
        assert_eq!(error, CREDITS_ERROR);
    }
}

#[test]
fn workspace_credit_refusal_with_a_full_five_hour_window() {
    workspace_credit_refusal(100.0, 31.0, Some(("5-hour", 3600)));
}

#[test]
fn workspace_credit_refusal_with_a_full_weekly_window() {
    workspace_credit_refusal(12.0, 100.0, Some(("Weekly", 86400)));
}

#[test]
fn workspace_credit_refusal_without_a_full_window_keeps_codexs_message() {
    workspace_credit_refusal(12.0, 31.0, None);
}

#[test]
fn workspace_credit_refusal_with_windows_in_the_error_needs_no_read() {
    let now = i64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()).unwrap();
    let reset = now + 3600;
    let mut codex = Codex::default();
    let completed = serde_json::json!({"method": "turn/completed", "params": {"turn": {
        "status": "failed",
        "error": {
            "message": CREDITS_ERROR,
            "rate_limit_reached_type": "workspace_member_credits_depleted",
            "rateLimits": {"primary": {"usedPercent": 100.0, "windowDurationMins": 300, "resetsAt": reset}}
        }
    }}});
    let decoded = codex.decode(&completed.to_string());
    assert_eq!(decoded.replies, Vec::<String>::new());
    assert_eq!(usage_updates(&decoded.events)[0].limited_until, Some(reset));
    assert!(matches!(decoded.events.last(), Some(Event::TurnFinished { error: Some(reason) })
            if reason.starts_with("ChatGPT hit its 5-hour limit (resets ")));
}

const ACCOUNT: &str = "00000000-0000-4000-8000-000000000001";
const FIRST_CREDIT: &str = "RateLimitResetCredit_00000000000000000000000000000001";

/// A reset as the test compares it: its id, windows, expiry and whether it applies.
type Listed<'a> = (Option<&'a str>, &'a [String], Option<i64>, bool);

#[test]
fn the_probe_reads_the_accounts_limit_resets() {
    let mut probe = ar_codex::usage::UsageProbe::default();
    let events: Vec<Event> = lines("rate-limit-resets").iter().flat_map(|line| probe.decode(line).events).collect();
    let [update] = usage_updates(&events).try_into().unwrap();
    let resets = update.limit_resets.expect("the resets");
    assert_eq!(resets.available_count, 2);
    assert_eq!(resets.account_id.as_deref(), Some(ACCOUNT));
    // Each one is listed, so the user picks one rather than the next.
    assert!(!resets.apply_next);
    let listed: Vec<Listed<'_>> = resets
        .resets
        .iter()
        .map(|reset| (reset.id.as_deref(), reset.windows.as_slice(), reset.expires_at, reset.can_apply))
        .collect();
    let full = ["Full reset (Weekly + 5 hr)".to_owned()];
    assert_eq!(
        listed,
        [
            (Some(FIRST_CREDIT), &full[..], Some(1_797_115_021), true),
            (Some("RateLimitResetCredit_00000000000000000000000000000002"), &full[..], Some(1_798_265_755), true),
        ]
    );
    // One expired: one left, and only the other can be applied.
    assert_eq!(resets.remaining(1_797_115_021), 1);
    assert!(!resets.can_apply(Some(FIRST_CREDIT), 1_797_115_021));
    assert!(resets.can_apply(Some(FIRST_CREDIT), 1_797_115_020));
}

fn redeem(lines: &[String], account: &str) -> (Vec<String>, Vec<Event>) {
    let request = ResetRequest {
        account_id: Some(account.into()),
        credit_id: Some(FIRST_CREDIT.into()),
        idempotency_key: "attempt-1".into(),
    };
    let mut probe = ar_codex::usage::UsageProbe::redeem(request);
    let mut replies = probe.handshake();
    let mut events = Vec::new();
    for line in lines {
        let decoded = probe.decode(line);
        replies.extend(decoded.replies);
        events.extend(decoded.events);
    }
    (replies, events)
}

fn applied(events: &[Event]) -> Vec<Result<(), String>> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::LimitResetApplied(result) => Some(result.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn applying_a_reset_checks_the_account_then_consumes_that_credit() {
    let (replies, events) = redeem(&lines("reset-consume"), ACCOUNT);
    let initialize: Value = serde_json::from_str(&replies[0]).unwrap();
    // The consume method is behind the app server's experimental API.
    assert_eq!(initialize["params"]["capabilities"]["experimentalApi"], true);
    let methods: Vec<String> = replies.iter().filter_map(|line| method(line)).collect();
    assert_eq!(
        methods,
        ["initialize", "initialized", "account/rateLimits/read", "account/rateLimitResetCredit/consume"]
    );
    let consume: Value = serde_json::from_str(replies.last().unwrap()).unwrap();
    assert_eq!(consume["params"]["creditId"], FIRST_CREDIT);
    assert_eq!(consume["params"]["idempotencyKey"], "attempt-1");
    // The reader doesn't take the read for usage: only the outcome comes out.
    assert_eq!(usage_updates(&events).len(), 0);
    assert_eq!(applied(&events), [Ok(())]);
}

#[test]
fn applying_a_reset_says_why_codex_refused_it() {
    let mut recorded = lines("reset-consume");
    let consume = recorded.pop().unwrap();
    for (outcome, said) in [
        ("nothingToReset", Err("No ChatGPT usage window is eligible for a reset.".to_owned())),
        ("noCredit", Err("This limit reset is no longer available.".to_owned())),
        ("alreadyRedeemed", Ok(())),
    ] {
        let mut lines = recorded.clone();
        lines.push(consume.replace(r#""reset""#, &format!("\"{outcome}\"")));
        assert_eq!(applied(&redeem(&lines, ACCOUNT).1), [said]);
    }
}

#[test]
fn applying_a_reset_on_another_account_spends_nothing() {
    let (replies, events) = redeem(&lines("reset-consume")[..2], "someone-else");
    assert!(!replies.iter().filter_map(|line| method(line)).any(|method| method.contains("consume")));
    assert_eq!(applied(&events), [Err("Couldn't verify the ChatGPT account. Refresh usage and try again.".to_owned())]);
}
