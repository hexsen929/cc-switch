//! User-opted-in Magpie Provider check-ins, persisted per package account.
//!
//! Automatic check-ins are off for every account by default. The worker only
//! invokes a package after re-reading the registry and confirming the account,
//! process permission, runtime, and `auth.checkin` capability. Daily outcomes
//! use Magpie's Beijing-day boundary, retry failed/pending operations after 30
//! minutes, and honor an earlier vendor-provided `until` timestamp.

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use chrono::{DateTime, FixedOffset, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::Manager;
use tokio::sync::Mutex;

use crate::{proxy::provider_plugin_rpc::ProviderPluginRuntimeManager, store::AppState};

const FIRST_LOOK_DELAY: Duration = Duration::from_secs(2 * 60);
const TICK_INTERVAL: Duration = Duration::from_secs(30 * 60);
const MAX_STATE_BYTES: u64 = 1024 * 1024;
const MAX_STATE_ROWS: usize = 20_000;
const RETRY_DELAY_MS: i64 = 30 * 60 * 1000;
const BEIJING_NOON_HOUR: u32 = 12;

static CHECKIN_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckinLedger {
    #[serde(default)]
    accounts: BTreeMap<String, CheckinRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckinRecord {
    day: String,
    last_attempt_ms: i64,
    outcome: String,
    #[serde(default)]
    until_ms: Option<i64>,
    #[serde(default)]
    claimed: bool,
}

fn ledger_path() -> PathBuf {
    crate::config::get_app_config_dir().join("magpie-provider-checkins.json")
}

fn account_key(plugin: &str, provider: &str, account: &str) -> String {
    serde_json::to_string(&[plugin, provider, account]).unwrap_or_default()
}

fn beijing_now() -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&FixedOffset::east_opt(8 * 3600).expect("UTC+8 is valid"))
}

fn read_ledger(path: &std::path::Path) -> Result<CheckinLedger, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CheckinLedger::default())
        }
        Err(error) => return Err(format!("could not read check-in state: {error}")),
    };
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err("check-in state exceeds its size limit".into());
    }
    let ledger: CheckinLedger = serde_json::from_slice(&bytes)
        .map_err(|_| "check-in state is not valid JSON".to_owned())?;
    if ledger.accounts.len() > MAX_STATE_ROWS {
        return Err("check-in state has too many account records".into());
    }
    Ok(ledger)
}

fn write_ledger(path: &std::path::Path, ledger: &CheckinLedger) -> Result<(), String> {
    let bytes = serde_json::to_vec(ledger).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_STATE_BYTES as usize || ledger.accounts.len() > MAX_STATE_ROWS {
        return Err("check-in state exceeds its storage limit".into());
    }
    crate::config::atomic_write_private(path, &bytes).map_err(|error| error.to_string())
}

fn due(record: Option<&CheckinRecord>, now: DateTime<FixedOffset>) -> bool {
    let Some(record) = record else {
        return true;
    };
    let now_ms = now.timestamp_millis();
    if record.until_ms.is_some_and(|until_ms| until_ms > now_ms) {
        return false;
    }
    if record.outcome == "failed" || record.outcome == "pending" {
        return now_ms.saturating_sub(record.last_attempt_ms) >= RETRY_DELAY_MS;
    }
    if record.until_ms.is_some() {
        return true;
    }
    let today = now.date_naive().to_string();
    if record.day != today {
        return true;
    }
    if record.claimed {
        return false;
    }
    // Magpie re-asks a pre-noon Beijing `done` answer because vendor days may
    // turn later. Once noon passes, that day's answer is settled.
    record.outcome == "done"
        && now.hour() < BEIJING_NOON_HOUR
        && now_ms.saturating_sub(record.last_attempt_ms) >= RETRY_DELAY_MS
}

fn outcome_record(
    previous: Option<&CheckinRecord>,
    now: DateTime<FixedOffset>,
    result: &Value,
) -> CheckinRecord {
    let outcome = result
        .get("outcome")
        .and_then(Value::as_str)
        .filter(|outcome| {
            matches!(
                *outcome,
                "claimed"
                    | "done"
                    | "ineligible"
                    | "inactive"
                    | "captcha"
                    | "action_required"
                    | "failed"
            )
        })
        .unwrap_or("failed")
        .to_owned();
    let until_ms = result.get("until").and_then(Value::as_str).and_then(|raw| {
        DateTime::parse_from_rfc3339(raw)
            .ok()
            .map(|value| value.timestamp_millis())
    });
    CheckinRecord {
        day: now.date_naive().to_string(),
        last_attempt_ms: now.timestamp_millis(),
        claimed: outcome == "claimed" || previous.is_some_and(|record| record.claimed),
        outcome,
        until_ms,
    }
}

/// Start the periodic worker after the initial two-minute settling period.
pub fn start_worker(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_LOOK_DELAY).await;
        loop {
            run_once(&app).await;
            tokio::time::sleep(TICK_INTERVAL).await;
        }
    });
}

async fn run_once(app: &tauri::AppHandle) {
    let db = {
        let Some(state) = app.try_state::<AppState>() else {
            return;
        };
        state.db.clone()
    };
    let Ok(registry) = db.get_provider_plugin_registry() else {
        return;
    };
    let _serial = CHECKIN_LOCK.lock().await;
    let path = ledger_path();
    let mut ledger = match read_ledger(&path) {
        Ok(ledger) => ledger,
        Err(error) => {
            log::warn!("[MagpieCheckin] {error}; leaving the state file untouched");
            return;
        }
    };
    let now = beijing_now();
    let manager = ProviderPluginRuntimeManager::global();

    for (plugin_id, plugin) in &registry.plugins {
        if !plugin.enabled || !plugin.granted_permissions.process_execution {
            continue;
        }
        if plugin.scheduled_checkin_accounts.is_empty() {
            continue;
        }
        let host = match manager.host_for(plugin_id, plugin).await {
            Ok(host) => host,
            Err(error) => {
                log::debug!("[MagpieCheckin] plugin {plugin_id} is unavailable: {error}");
                continue;
            }
        };
        let info = match tokio::time::timeout(
            Duration::from_secs(30),
            host.call("provider.providers", json!({})),
        )
        .await
        {
            Ok(Ok(info)) => info,
            Ok(Err(error)) => {
                log::debug!("[MagpieCheckin] plugin {plugin_id} discovery failed: {error}");
                continue;
            }
            Err(_) => continue,
        };
        let Some(providers) = info.get("providers").and_then(Value::as_array) else {
            continue;
        };
        for provider_info in providers {
            let Some(provider_id) = provider_info.get("id").and_then(Value::as_str) else {
                continue;
            };
            let checkin_supported = provider_info
                .get("capabilities")
                .and_then(Value::as_array)
                .is_some_and(|capabilities| {
                    capabilities
                        .iter()
                        .any(|capability| capability == "checkin")
                });
            if !checkin_supported {
                continue;
            }
            let Some(selected_accounts) = plugin.scheduled_checkin_accounts.get(provider_id) else {
                continue;
            };
            let Some(accounts) = provider_info.get("accounts").and_then(Value::as_array) else {
                continue;
            };
            for account_info in accounts {
                let Some(account_id) = account_info.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if !selected_accounts.contains(account_id)
                    || account_info.get("authenticated").and_then(Value::as_bool) != Some(true)
                {
                    continue;
                }
                let key = account_key(plugin_id, provider_id, account_id);
                if !due(ledger.accounts.get(&key), now) {
                    continue;
                }
                let previous = ledger.accounts.get(&key).cloned();
                ledger.accounts.insert(
                    key.clone(),
                    CheckinRecord {
                        day: now.date_naive().to_string(),
                        last_attempt_ms: now.timestamp_millis(),
                        outcome: "pending".into(),
                        until_ms: None,
                        claimed: previous.as_ref().is_some_and(|record| record.claimed),
                    },
                );
                if let Err(error) = write_ledger(&path, &ledger) {
                    log::warn!("[MagpieCheckin] could not persist check-in intent: {error}");
                    return;
                }
                // Re-read permissions immediately before the request. A package
                // disabled while discovery ran must not receive a new call.
                let still_allowed = db
                    .get_provider_plugin_registry()
                    .ok()
                    .and_then(|current| current.plugins.get(plugin_id).cloned())
                    .is_some_and(|current| {
                        current.enabled
                            && current.granted_permissions.process_execution
                            && current
                                .scheduled_checkin_accounts
                                .get(provider_id)
                                .is_some_and(|accounts| accounts.contains(account_id))
                            && current.content_sha256 == plugin.content_sha256
                    });
                if !still_allowed {
                    ledger.accounts.remove(&key);
                    let _ = write_ledger(&path, &ledger);
                    continue;
                }
                let result = tokio::time::timeout(
                    Duration::from_secs(125),
                    host.call(
                        "provider.checkin",
                        json!({"provider": provider_id, "account": account_id}),
                    ),
                )
                .await;
                let result = match result {
                    Ok(Ok(result)) => result,
                    Ok(Err(error)) => {
                        log::debug!("[MagpieCheckin] plugin {plugin_id} check-in failed: {error}");
                        json!({"outcome":"failed"})
                    }
                    Err(_) => {
                        log::debug!("[MagpieCheckin] plugin {plugin_id} check-in timed out");
                        json!({"outcome":"failed"})
                    }
                };
                ledger.accounts.insert(
                    key,
                    outcome_record(previous.as_ref(), beijing_now(), &result),
                );
                if let Err(error) = write_ledger(&path, &ledger) {
                    log::warn!("[MagpieCheckin] could not persist check-in result: {error}");
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(value).unwrap()
    }

    #[test]
    fn checkin_runs_once_per_beijing_day_and_honors_until() {
        let now = at("2026-12-14T11:00:00+08:00");
        let claimed = CheckinRecord {
            day: now.date_naive().to_string(),
            last_attempt_ms: now.timestamp_millis() - RETRY_DELAY_MS,
            outcome: "claimed".into(),
            until_ms: None,
            claimed: true,
        };
        assert!(!due(Some(&claimed), now));
        let until = CheckinRecord {
            outcome: "inactive".into(),
            until_ms: Some(now.timestamp_millis() + 60_000),
            claimed: false,
            ..claimed.clone()
        };
        assert!(!due(Some(&until), now));
        assert!(due(Some(&until), now + chrono::Duration::minutes(1)));
    }

    #[test]
    fn failed_and_early_done_retries_are_bounded_to_thirty_minutes() {
        let now = at("2026-12-14T09:00:00+08:00");
        let mut record = CheckinRecord {
            day: now.date_naive().to_string(),
            last_attempt_ms: now.timestamp_millis(),
            outcome: "failed".into(),
            until_ms: None,
            claimed: false,
        };
        assert!(!due(Some(&record), now + chrono::Duration::minutes(29)));
        assert!(due(Some(&record), now + chrono::Duration::minutes(30)));
        record.outcome = "done".into();
        assert!(!due(Some(&record), now + chrono::Duration::minutes(29)));
        assert!(due(Some(&record), now + chrono::Duration::minutes(30)));
        record.last_attempt_ms = at("2026-12-14T11:45:00+08:00").timestamp_millis();
        assert!(!due(Some(&record), at("2026-12-14T12:00:00+08:00")));
    }

    #[test]
    fn outcome_preserves_a_claim_for_later_done_results() {
        let now = at("2026-12-14T13:00:00+08:00");
        let previous = CheckinRecord {
            claimed: true,
            ..Default::default()
        };
        let record = outcome_record(Some(&previous), now, &json!({"outcome":"done"}));
        assert!(record.claimed);
        assert_eq!(record.outcome, "done");
    }
}
