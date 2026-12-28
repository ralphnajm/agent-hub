//! The `app_usage` tool, a bot's only: how the app itself is used, as totals
//! over a range of days ([`ar_data::app_usage`]). It reads names from a fixed
//! list, counts and waits; there's nothing else to read.

use std::collections::BTreeMap;

use jiff::ToSpan as _;
use jiff::civil::Date;
use serde_json::{Value, json};

use ar_data::Reader;
use ar_data::app_usage::{self, Command, KEEP_DAYS, Place, SearchTab, Total, What};

pub const TOOL: &str = "app_usage";

/// How many days it covers unless told otherwise.
const DEFAULT_DAYS: i64 = 7;

pub fn definition() -> Value {
    let day = |what: &str| json!({ "type": "string", "format": "date", "description": what });
    json!({
        "name": TOOL,
        "description": "How the user uses Agent Hub itself, counted on this computer and kept 90 days: totals over a range of days. opened: how often each screen, tab or panel came on screen. commands: how often each command ran, by shortcut, button or menu (many have only some of these). search: how often the global search closed on each tab with a result opened (result_opened) or without (closed). first_answer: how long the user waited from sending a message to the agent's first words or question, in chats and in bots' threads: how many, the average in seconds, and how many took how long. never lists what the app counts that didn't happen in the range; before counted_since nothing was counted, so a short range says little. It holds no text, titles or ids. Read-only. Use it to see which features are used, which aren't found and where the user waits.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "from": day("The first day, as YYYY-MM-DD. Six days before `to` when left out."),
                "to": day("The last day, included, as YYYY-MM-DD. Today when left out."),
            },
        },
        "annotations": { "readOnlyHint": true },
    })
}

/// The days asked for, both included, on `today`.
///
/// # Errors
/// A day that isn't one, or a range that ends before it starts.
pub fn parse(arguments: &Value, today: Date) -> Result<(Date, Date), String> {
    let day = |key: &str| match arguments.get(key).filter(|value| !value.is_null()) {
        Some(value) => value
            .as_str()
            .and_then(|text| text.trim().parse::<Date>().ok())
            .map(Some)
            .ok_or_else(|| format!("Give {key} as a day, such as {today}.")),
        None => Ok(None),
    };
    let to = day("to")?.unwrap_or(today);
    let from = day("from")?.unwrap_or_else(|| to.saturating_sub((DEFAULT_DAYS - 1).days()));
    if from > to {
        return Err(format!("from ({from}) is after to ({to})."));
    }
    Ok((from, to))
}

/// What the tool answers for the days `from` to `to`, as JSON.
///
/// # Errors
/// The totals can't be read.
pub fn report(read: &Reader<'_>, from: Date, to: Date) -> Result<String, ar_data::Error> {
    let totals = app_usage::totals(read, from, to)?;
    let of = |what: What| totals.iter().filter(move |total| total.what == what);
    let opened: BTreeMap<&str, i64> = of(What::Opened).map(|total| (total.name.as_str(), total.count)).collect();
    let commands = by_way(of(What::Ran));
    let search = by_way(of(What::Searched));
    let mut answers: BTreeMap<&str, Vec<&Total>> = BTreeMap::new();
    for total in of(What::Answered) {
        answers.entry(&total.name).or_default().push(total);
    }
    let answers: BTreeMap<&str, Value> = answers.into_iter().map(|(name, waits)| (name, waited(&waits))).collect();
    let never = json!({
        "opened": Place::ALL.iter().map(|place| place.name()).filter(|name| !opened.contains_key(name)).collect::<Vec<_>>(),
        "commands": Command::ALL.iter().map(|command| command.name()).filter(|name| !commands.contains_key(name)).collect::<Vec<_>>(),
        "search": SearchTab::ALL.iter().map(|tab| tab.name()).filter(|name| !search.contains_key(name)).collect::<Vec<_>>(),
    });
    let answer = json!({
        "from": from.to_string(),
        "to": to.to_string(),
        "counted_since": app_usage::first_day(read)?.map(|day| day.to_string()),
        "kept_days": KEEP_DAYS,
        "opened": opened,
        "commands": commands,
        "search": search,
        "first_answer": answers,
        "never": never,
    });
    Ok(serde_json::to_string_pretty(&answer).unwrap_or_default())
}

/// Each name's counts by the way it went.
fn by_way<'a>(totals: impl Iterator<Item = &'a Total>) -> BTreeMap<&'a str, BTreeMap<&'a str, i64>> {
    let mut names: BTreeMap<&str, BTreeMap<&str, i64>> = BTreeMap::new();
    for total in totals {
        names.entry(&total.name).or_default().insert(&total.way, total.count);
    }
    names
}

/// The waits of one kind of thread: how many, their average and how many took how long.
fn waited(totals: &[&Total]) -> Value {
    let count: i64 = totals.iter().map(|total| total.count).sum();
    let millis: i64 = totals.iter().map(|total| total.millis).sum();
    // To a tenth of a second.
    #[allow(clippy::cast_precision_loss)]
    let average = (millis / count.max(1) / 100) as f64 / 10.;
    let groups: serde_json::Map<String, Value> = app_usage::waits()
        .filter_map(|group| {
            let total = totals.iter().find(|total| total.way == group)?;
            Some((group.to_owned(), total.count.into()))
        })
        .collect();
    json!({ "count": count, "average_seconds": average, "waits": groups })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ar_data::Hub;
    use ar_data::app_usage::{Answerer, Count, How, Tally};
    use jiff::civil::date;

    use super::*;

    #[test]
    fn reads_the_range_of_days_asked_for() {
        let today = date(2026, 12, 28);
        assert_eq!(parse(&json!({}), today), Ok((date(2026, 12, 22), today)));
        assert_eq!(
            parse(&json!({"from": null, "to": "2026-12-10"}), today),
            Ok((date(2026, 12, 4), date(2026, 12, 10)))
        );
        assert_eq!(parse(&json!({"from": "2026-12-28"}), today), Ok((today, today)));
        assert!(parse(&json!({"from": "2026-12-29"}), today).unwrap_err().contains("is after"));
        assert!(parse(&json!({"from": "last week"}), today).unwrap_err().contains("such as 2026-12-28"));
        assert!(parse(&json!({"to": 5}), today).is_err());
    }

    #[test]
    fn answers_the_totals_of_the_days_and_what_never_happened() {
        let hub = Hub::in_memory().unwrap();
        let (first, last) = (date(2026, 12, 27), date(2026, 12, 28));
        let mut tally = Tally::new();
        tally.add(date(2026, 12, 1), Count::Opened(Place::Terminal));
        for day in [first, last] {
            tally.add(day, Count::Opened(Place::Ticket));
            tally.add(day, Count::Ran(Command::NewTicket, How::Shortcut));
        }
        tally.add(last, Count::Ran(Command::NewTicket, How::Button));
        tally.add(last, Count::Searched { tab: SearchTab::Files, opened: false });
        for seconds in [1, 4] {
            tally.add(last, Count::Answered { by: Answerer::Chat, after: Duration::from_secs(seconds) });
        }
        hub.add_app_usage(&tally).unwrap();
        let answer: Value = serde_json::from_str(&hub.read(|read| report(read, first, last)).unwrap()).unwrap();
        assert_eq!(answer["counted_since"], "2026-12-01");
        assert_eq!(answer["opened"], json!({ "ticket": 2 }));
        assert_eq!(answer["commands"], json!({ "new_ticket": { "button": 1, "shortcut": 2 } }));
        assert_eq!(answer["search"], json!({ "files": { "closed": 1 } }));
        assert_eq!(
            answer["first_answer"],
            json!({ "chat": { "count": 2, "average_seconds": 2.5, "waits": { "up_to_2s": 1, "up_to_5s": 1 } } })
        );
        let never = |list: &str| answer["never"][list].as_array().unwrap().clone();
        assert!(never("opened").contains(&json!("terminal")) && !never("opened").contains(&json!("ticket")));
        assert_eq!(never("commands").len(), Command::ALL.len() - 1);
        // Before anything was counted, it says so.
        let empty = Hub::in_memory().unwrap();
        let answer: Value = serde_json::from_str(&empty.read(|read| report(read, first, last)).unwrap()).unwrap();
        assert_eq!((&answer["counted_since"], &answer["opened"]), (&Value::Null, &json!({})));
    }
}
