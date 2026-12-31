//! How much of the plan is used: the agent's quota pools, each with meters,
//! as the app's usage windows, and the error of a turn the limit refused.

use agent_client_protocol_schema::v2::{
    Error, QuotaExceededErrorData, QuotaMeter, QuotaMeterStatus, QuotaPool, QuotaPoolState,
};
use ar_agents::usage::{Credits, UsageUpdate, UsageWindow, window_label};

/// The pools of the plan itself, on Claude Code and on Codex: the app names their windows plainly.
const PLAN_POOLS: [&str; 2] = ["plan", "codex"];
/// The pools of what's paid for beyond the plan.
const CREDIT_POOLS: [&str; 2] = ["extra_usage", "credits"];

/// Unix seconds of an ISO 8601 time.
fn seconds(time: Option<&str>) -> Option<i64> {
    time?.parse::<jiff::Timestamp>().ok().map(jiff::Timestamp::as_second)
}

/// What users call a window of the ISO 8601 length `PT5H` or `P7D`.
fn length(window: &str) -> Option<String> {
    let span: jiff::Span = window.parse().ok()?;
    let minutes = i64::from(span.get_months()) * 43_200
        + i64::from(span.get_weeks()) * 10_080
        + i64::from(span.get_days()) * 1_440
        + i64::from(span.get_hours()) * 60
        + span.get_minutes();
    u64::try_from(minutes).ok().filter(|minutes| *minutes > 0).map(window_label)
}

fn window(pool: &QuotaPool, meter: &QuotaMeter) -> Option<UsageWindow> {
    let (pool_id, meter_id) = (&*pool.pool_id.0, &*meter.meter_id.0);
    let length = meter
        .window
        .as_deref()
        .and_then(length)
        .or_else(|| meter.label.clone())
        .unwrap_or_else(|| meter_id.replace('_', " "));
    let (id, label) = if PLAN_POOLS.contains(&pool_id) {
        (meter_id.to_owned(), length)
    } else if let Some(model) = pool.label.as_deref().and_then(|label| label.strip_suffix(" weekly")) {
        // One model's weekly window, a pool of its own on Claude Code: `seven_day_opus`.
        (pool_id.to_owned(), format!("Weekly {model}"))
    } else {
        (format!("{pool_id}.{meter_id}"), format!("{} {length}", pool.label.as_deref().unwrap_or(pool_id)))
    };
    Some(UsageWindow { id, label, used_percent: meter.used_percent?, resets_at: seconds(meter.resets_at.as_deref()) })
}

fn credits(pool: &QuotaPool) -> Credits {
    let capped = pool.meters.iter().find(|meter| meter.limit.is_some());
    Credits {
        enabled: pool.state == Some(QuotaPoolState::Available),
        used: capped.and_then(|meter| meter.used),
        limit: capped.and_then(|meter| meter.limit),
        balance: pool.meters.iter().find_map(|meter| meter.remaining),
        currency: capped.and_then(|meter| meter.unit.clone()),
        used_percent: capped.and_then(|meter| meter.used_percent),
        ..Credits::default()
    }
}

/// What `pools` say, unless there are none, as before a plan's first turn.
/// It's never marked complete: that would drop what ACP has no word for,
/// such as the banked resets.
pub fn from_pools(pools: &[QuotaPool]) -> Option<UsageUpdate> {
    let is_credits = |pool: &&QuotaPool| CREDIT_POOLS.contains(&&*pool.pool_id.0);
    let windows: Vec<UsageWindow> = pools
        .iter()
        .filter(|pool| !is_credits(pool))
        .flat_map(|pool| pool.meters.iter().filter_map(|meter| window(pool, meter)))
        .collect();
    let credits = pools.iter().find(is_credits).map(credits);
    if windows.is_empty() && credits.is_none() {
        return None;
    }
    // Work goes again once the agent says so of every window of the plan;
    // that it's refused comes with the turn that was.
    let plan = pools.iter().find(|pool| PLAN_POOLS.contains(&&*pool.pool_id.0));
    let free = plan.is_some_and(|plan| {
        let ok = |meter: &QuotaMeter| matches!(meter.status, Some(QuotaMeterStatus::Ok | QuotaMeterStatus::Warning));
        !plan.meters.is_empty() && plan.meters.iter().all(ok)
    });
    Some(UsageUpdate { windows, limited: free.then_some(false), credits, ..UsageUpdate::default() })
}

/// The limit that refused a turn. Claude Code says when it resets with the
/// error; for Codex the full windows of the update before it tell.
pub fn from_error(error: &Error) -> UsageUpdate {
    let data: Option<QuotaExceededErrorData> = error.data.clone().and_then(|data| serde_json::from_value(data).ok());
    UsageUpdate {
        limited: Some(true),
        limited_until: data.and_then(|data| seconds(data.resets_at.as_deref())),
        // Codex says so also once the plan's own windows are used up, which then say what the limit is.
        reason: Some(error.message.clone())
            .filter(|message| !message.is_empty() && !message.starts_with("Your workspace is out of credits.")),
        ..UsageUpdate::default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(pools: serde_json::Value) -> Option<UsageUpdate> {
        from_pools(&serde_json::from_value::<Vec<QuotaPool>>(pools).unwrap())
    }

    #[test]
    fn a_models_own_window_and_the_credits_keep_the_ids_the_app_knows() {
        let update = read(json!([
            {"poolId": "plan", "meters": [
                {"meterId": "five_hour", "usedPercent": 12.5, "window": "PT5H", "status": "ok"},
                {"meterId": "seven_day", "usedPercent": 80, "window": "P7D", "status": "warning"}]},
            {"poolId": "seven_day_opus", "label": "Opus weekly", "meters": [
                {"meterId": "seven_day", "usedPercent": 100, "window": "P7D", "status": "exceeded"}]},
            {"poolId": "extra_usage", "label": "Extra usage", "state": "available", "meters": [
                {"meterId": "monthly_cap", "used": 3.5, "limit": 20, "unit": "USD", "usedPercent": 17.5}]},
        ]))
        .unwrap();
        let named: Vec<_> = update.windows.iter().map(|window| (window.id.as_str(), window.label.as_str())).collect();
        assert_eq!(named, [("five_hour", "5-hour"), ("seven_day", "Weekly"), ("seven_day_opus", "Weekly Opus")]);
        // The plan itself still takes work.
        assert_eq!(update.limited, Some(false));
        let credits = update.credits.unwrap();
        assert!(credits.available());
        assert_eq!((credits.used, credits.limit, credits.currency.as_deref()), (Some(3.5), Some(20.0), Some("USD")));
        assert_eq!(read(json!([])), None);
    }
}
