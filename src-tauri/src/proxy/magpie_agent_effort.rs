//! Device-local Magpie Agent effort preferences and request matching.

use crate::app_config::AppType;
use serde_json::Value;

pub use crate::settings::MagpieAgentEffortPreference;

const MAX_AGENT_IDS: usize = 256;
const MAX_USER_AGENT_PREFIXES: usize = 32;
const MAX_MODEL_IDS: usize = 512;
const MAX_TEXT_BYTES: usize = 256;
const LEVELS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Copy)]
enum EffortProtocol {
    Anthropic,
    Chat,
    Responses,
    Gemini,
}

fn protocol_for(app_type: &AppType, endpoint: &str) -> Option<EffortProtocol> {
    let endpoint = endpoint.split('?').next().unwrap_or(endpoint);
    if endpoint.contains("/messages") {
        Some(EffortProtocol::Anthropic)
    } else if endpoint.contains("/chat/completions") {
        Some(EffortProtocol::Chat)
    } else if endpoint.contains("/responses") {
        Some(EffortProtocol::Responses)
    } else if endpoint.contains(":generateContent")
        || endpoint.contains(":streamGenerateContent")
        || endpoint.contains("/v1beta/")
    {
        Some(EffortProtocol::Gemini)
    } else {
        match app_type {
            AppType::Claude | AppType::ClaudeDesktop => Some(EffortProtocol::Anthropic),
            AppType::Codex | AppType::GrokBuild => Some(EffortProtocol::Responses),
            AppType::Gemini | AppType::Agy => Some(EffortProtocol::Gemini),
            _ => None,
        }
    }
}

fn vertex_budget_range(model: &str) -> Option<(u64, u64, u64)> {
    if model.starts_with("gemini-2.5-pro") {
        Some((128, 128, 32_768))
    } else if model.starts_with("gemini-2.5-flash-lite") {
        Some((0, 512, 24_576))
    } else if model.starts_with("gemini-2.5-flash") {
        Some((0, 1, 24_576))
    } else {
        None
    }
}

pub fn all() -> Vec<MagpieAgentEffortPreference> {
    crate::settings::get_settings()
        .magpie_agent_effort_preferences
        .into_values()
        .collect()
}

fn validate(
    mut preference: MagpieAgentEffortPreference,
) -> Result<MagpieAgentEffortPreference, String> {
    preference.agent_id = preference.agent_id.trim().to_ascii_lowercase();
    preference.model_prefix = preference.model_prefix.trim().to_owned();
    preference.effort = preference.effort.trim().to_ascii_lowercase();
    if preference.agent_id.is_empty()
        || preference.agent_id.len() > MAX_TEXT_BYTES
        || preference.agent_id.chars().any(char::is_control)
    {
        return Err("Magpie Agent id is invalid".into());
    }
    if !preference.effort.is_empty() && !LEVELS.contains(&preference.effort.as_str()) {
        return Err("Magpie Agent effort is unsupported".into());
    }
    if preference.model_prefix.len() > MAX_TEXT_BYTES
        || preference.model_prefix.chars().any(char::is_control)
    {
        return Err("Magpie Agent model prefix is invalid".into());
    }
    preference.user_agent_prefixes = preference
        .user_agent_prefixes
        .into_iter()
        .map(|prefix| prefix.trim().to_ascii_lowercase())
        .filter(|prefix| !prefix.is_empty())
        .collect();
    preference.user_agent_prefixes.sort();
    preference.user_agent_prefixes.dedup();
    if preference.user_agent_prefixes.len() > MAX_USER_AGENT_PREFIXES
        || preference
            .user_agent_prefixes
            .iter()
            .any(|prefix| prefix.len() > 128 || prefix.chars().any(char::is_control))
    {
        return Err("Magpie Agent User-Agent prefixes are invalid".into());
    }
    if preference.models.len() > MAX_MODEL_IDS {
        return Err("Too many Magpie Agent models for effort selection".into());
    }
    for model in &mut preference.models {
        model.id = model.id.trim().to_owned();
        model.efforts = model
            .efforts
            .iter()
            .map(|level| level.trim().to_ascii_lowercase())
            .filter(|level| LEVELS.contains(&level.as_str()))
            .collect();
        model.efforts.sort();
        model.efforts.dedup();
        if model.id.is_empty()
            || model.id.len() > MAX_TEXT_BYTES
            || model.id.chars().any(char::is_control)
            || model.efforts.len() > LEVELS.len()
        {
            return Err("Magpie Agent model effort metadata is invalid".into());
        }
    }
    preference.models.sort_by(|a, b| a.id.cmp(&b.id));
    preference.models.dedup_by(|a, b| a.id == b.id);

    if !preference.effort.is_empty() && preference.user_agent_prefixes.is_empty() {
        return Err("Magpie Agent effort needs a declared User-Agent prefix".into());
    }
    Ok(preference)
}

pub fn set(
    preference: MagpieAgentEffortPreference,
) -> Result<Vec<MagpieAgentEffortPreference>, String> {
    let preference = validate(preference)?;
    let existing = crate::settings::get_settings().magpie_agent_effort_preferences;
    if !preference.effort.is_empty()
        && existing.len() >= MAX_AGENT_IDS
        && !existing.contains_key(&preference.agent_id)
    {
        return Err("Too many Magpie Agent effort preferences".into());
    }
    if preference.effort.is_empty() {
        let agent_id = preference.agent_id.clone();
        crate::settings::mutate_settings(|settings| {
            settings.magpie_agent_effort_preferences.remove(&agent_id);
        })
        .map_err(|error| error.to_string())?;
    } else {
        crate::settings::mutate_settings_checked(|settings| {
            if settings.magpie_agent_effort_preferences.len() >= MAX_AGENT_IDS
                && !settings
                    .magpie_agent_effort_preferences
                    .contains_key(&preference.agent_id)
            {
                return Err(crate::error::AppError::Config(
                    "Too many Magpie Agent effort preferences".into(),
                ));
            }
            settings
                .magpie_agent_effort_preferences
                .insert(preference.agent_id.clone(), preference);
            Ok(())
        })
        .map_err(|error| error.to_string())?;
    }
    Ok(all())
}

/// Pick the explicit per-Agent override for an incoming request. Requests
/// with their own effort are left to the user, and unknown/non-reasoning
/// models do not receive speculative effort fields.
pub fn requested_override(
    preferences: &[MagpieAgentEffortPreference],
    user_agent: &str,
    model_id: &str,
    app_type: &AppType,
    endpoint: &str,
    body: &Value,
) -> Option<String> {
    if body.pointer("/thinking/type").and_then(Value::as_str) == Some("disabled") {
        return None;
    }
    let protocol = protocol_for(app_type, endpoint)?;
    let explicit_paths: &[&str] = match protocol {
        EffortProtocol::Anthropic => &[
            "/output_config/effort",
            "/thinking/budget_tokens",
            "/reasoning_effort",
        ],
        EffortProtocol::Responses => &["/reasoning/effort", "/reasoning_effort"],
        EffortProtocol::Chat => &["/reasoning_effort"],
        EffortProtocol::Gemini => &[
            "/generationConfig/thinkingConfig/thinkingLevel",
            "/generation_config/thinking_config/thinking_level",
        ],
    };
    let mut explicit = explicit_paths.iter().any(|path| {
        body.pointer(path).is_some_and(|value| {
            value.is_number() || value.as_str().is_some_and(|value| !value.trim().is_empty())
        })
    });
    if matches!(protocol, EffortProtocol::Gemini) {
        for path in [
            "/generationConfig/thinkingConfig/thinkingBudget",
            "/generation_config/thinking_config/thinking_budget",
        ] {
            if let Some(budget) = body.pointer(path).and_then(Value::as_i64) {
                explicit |= budget != -1;
            } else if body.pointer(path).is_some() {
                explicit = true;
            }
        }
    }
    if explicit {
        return None;
    }
    let user_agent = user_agent.trim().to_ascii_lowercase();
    let model_id = model_id.trim();
    let entry = preferences
        .iter()
        .filter_map(|entry| {
            entry
                .user_agent_prefixes
                .iter()
                .filter(|prefix| user_agent.starts_with(&prefix.to_ascii_lowercase()))
                .map(|prefix| (prefix.len(), entry))
                .max_by_key(|(length, _)| *length)
        })
        .max_by_key(|(length, _)| *length)
        .map(|(_, entry)| entry)?;
    let model_id = model_id
        .strip_prefix(&entry.model_prefix)
        .unwrap_or(model_id);
    let model = entry.models.iter().find(|model| model_id == model.id)?;
    if !model.reasoning && model.efforts.is_empty() {
        return None;
    }
    let levels = if model.efforts.is_empty() {
        vec!["low", "medium", "high"]
    } else {
        model.efforts.iter().map(String::as_str).collect()
    };
    if !levels.contains(&entry.effort.as_str()) {
        let candidates = levels
            .iter()
            .copied()
            .filter(|level| *level != "none")
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return levels.contains(&"none").then(|| "none".to_owned());
        }
        let rank = LEVELS.iter().position(|level| *level == entry.effort)?;
        let nearest = candidates
            .iter()
            .filter_map(|level| {
                LEVELS
                    .iter()
                    .position(|candidate| candidate == level)
                    .map(|candidate_rank| (candidate_rank.abs_diff(rank), candidate_rank, *level))
            })
            .min_by_key(|(distance, candidate_rank, _)| {
                (*distance, std::cmp::Reverse(*candidate_rank))
            })
            .map(|(_, _, level)| level.to_owned())?;
        return Some(nearest);
    }
    Some(entry.effort.clone())
}

pub fn declared_model_efforts(
    preferences: &[MagpieAgentEffortPreference],
    user_agent: &str,
    model_id: &str,
) -> Vec<String> {
    let user_agent = user_agent.trim().to_ascii_lowercase();
    let entry = preferences
        .iter()
        .filter_map(|entry| {
            entry
                .user_agent_prefixes
                .iter()
                .filter(|prefix| user_agent.starts_with(&prefix.to_ascii_lowercase()))
                .map(|prefix| (prefix.len(), entry))
                .max_by_key(|(length, _)| *length)
        })
        .max_by_key(|(length, _)| *length)
        .map(|(_, entry)| entry);
    let Some(entry) = entry else {
        return Vec::new();
    };
    let model_id = model_id
        .strip_prefix(&entry.model_prefix)
        .unwrap_or(model_id.trim());
    entry
        .models
        .iter()
        .find(|model| model.id == model_id)
        .map(|model| model.efforts.clone())
        .unwrap_or_default()
}

pub fn apply_override(
    app_type: &AppType,
    endpoint: &str,
    body: &mut Value,
    model: &str,
    effort: &str,
    efforts: &[String],
) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    match protocol_for(app_type, endpoint) {
        Some(EffortProtocol::Anthropic) => {
            if effort == "none" {
                object.insert("thinking".into(), serde_json::json!({"type":"disabled"}));
                return;
            }
            let level = if effort == "minimal" { "low" } else { effort };
            let budget: u64 = match level {
                "low" => 4096,
                "medium" => 10_000,
                "high" => 24_000,
                "xhigh" | "max" => 32_000,
                _ => return,
            };
            let max_tokens = object.get("max_tokens").and_then(Value::as_u64);
            let budget = max_tokens.map_or(budget, |maximum| budget.min(maximum.saturating_sub(1)));
            if budget < 1024 {
                return;
            }
            let thinking_type = object
                .get("thinking")
                .and_then(Value::as_object)
                .and_then(|thinking| thinking.get("type"))
                .and_then(Value::as_str);
            if thinking_type == Some("adaptive") {
                let output = object
                    .entry("output_config")
                    .or_insert_with(|| serde_json::json!({}));
                if let Some(output) = output.as_object_mut() {
                    output.insert("effort".into(), Value::String(level.to_owned()));
                }
            } else {
                object.insert(
                    "thinking".into(),
                    serde_json::json!({"type":"enabled", "budget_tokens":budget}),
                );
                if let Some(output) = object
                    .get_mut("output_config")
                    .and_then(Value::as_object_mut)
                {
                    if output.contains_key("effort") {
                        output.insert("effort".into(), Value::String(level.to_owned()));
                    }
                }
            }
        }
        Some(EffortProtocol::Responses) => {
            let reasoning = object
                .entry("reasoning")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(reasoning) = reasoning.as_object_mut() {
                reasoning.insert("effort".into(), Value::String(effort.to_owned()));
            }
        }
        Some(EffortProtocol::Chat) => {
            object.insert("reasoning_effort".into(), Value::String(effort.to_owned()));
        }
        Some(EffortProtocol::Gemini) => {
            let lowered = model
                .trim_start_matches("models/")
                .rsplit('/')
                .next()
                .unwrap_or(model)
                .to_ascii_lowercase();
            if lowered.starts_with("gemini-1") || lowered.starts_with("gemini-2.0") {
                return;
            }
            let key = if object.contains_key("generation_config") {
                "generation_config"
            } else {
                "generationConfig"
            };
            let config = object.entry(key).or_insert_with(|| serde_json::json!({}));
            let Some(config) = config.as_object_mut() else {
                return;
            };
            let thinking_key = if config.contains_key("thinking_config") {
                "thinking_config"
            } else {
                "thinkingConfig"
            };
            let thinking = config
                .entry(thinking_key)
                .or_insert_with(|| serde_json::json!({}));
            let Some(thinking) = thinking.as_object_mut() else {
                return;
            };
            let include = thinking
                .get("includeThoughts")
                .or_else(|| thinking.get("include_thoughts"))
                .cloned();
            thinking.clear();
            if let Some(include) = include {
                thinking.insert("includeThoughts".into(), include);
            }
            if let Some((off, least, most)) = vertex_budget_range(&lowered) {
                let level = if effort == "none" { "none" } else { effort };
                let requested: u64 = match level {
                    "none" => off,
                    "minimal" | "low" => 4096,
                    "medium" => 10_000,
                    "high" => 24_000,
                    "xhigh" | "max" => 32_000,
                    _ => return,
                };
                thinking.insert(
                    "thinkingBudget".into(),
                    Value::from(if level == "none" {
                        off
                    } else {
                        requested.max(least).min(most)
                    }),
                );
                return;
            }
            let level = match effort {
                "none" => "low",
                "minimal" => "minimal",
                "low" | "medium" | "high" => effort,
                "xhigh" | "max" if efforts.iter().any(|level| level == effort) => effort,
                "xhigh" | "max" => "high",
                _ => return,
            };
            thinking.insert(
                "thinkingLevel".into(),
                Value::String(level.to_ascii_uppercase()),
            );
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_config::AppType;
    use crate::settings::MagpieEffortModel;
    use serde_json::json;

    #[test]
    fn validates_and_persists_preferences_by_agent() {
        let preference = validate(MagpieAgentEffortPreference {
            agent_id: " Agent-X ".into(),
            model_prefix: "".into(),
            user_agent_prefixes: vec!["Agent-X/".into()],
            models: vec![MagpieEffortModel {
                id: "reasoning-model".into(),
                reasoning: true,
                efforts: vec!["high".into(), "low".into(), "invalid".into()],
            }],
            effort: "HIGH".into(),
        })
        .expect("preference validation");
        assert_eq!(preference.agent_id, "agent-x");
        assert_eq!(preference.effort, "high");
        assert_eq!(preference.models[0].efforts, ["high", "low"]);
    }

    #[test]
    fn rejects_invalid_effort_and_clears_empty_selection() {
        let base = MagpieAgentEffortPreference {
            agent_id: "agent-x".into(),
            model_prefix: "magpie/".into(),
            user_agent_prefixes: vec!["agent-x".into()],
            models: vec![MagpieEffortModel {
                id: "model".into(),
                reasoning: true,
                efforts: Vec::new(),
            }],
            effort: "turbo".into(),
        };
        assert!(validate(base.clone()).is_err());
        assert!(validate(MagpieAgentEffortPreference {
            effort: "high".into(),
            ..base.clone()
        })
        .is_ok());
        assert!(validate(MagpieAgentEffortPreference {
            effort: String::new(),
            ..base
        })
        .is_ok());
    }

    #[test]
    fn matches_agent_and_reasoning_model_without_overriding_explicit_effort() {
        let preference = MagpieAgentEffortPreference {
            agent_id: "plugged-claude".into(),
            model_prefix: "magpie/".into(),
            user_agent_prefixes: vec!["Claude-Code/".into()],
            models: vec![MagpieEffortModel {
                id: "claude-model".into(),
                reasoning: true,
                efforts: vec!["low".into(), "high".into()],
            }],
            effort: "medium".into(),
        };
        assert_eq!(
            requested_override(
                std::slice::from_ref(&preference),
                "claude-code/2.1",
                "magpie/claude-model",
                &AppType::Claude,
                "/v1/messages",
                &json!({"model":"claude-model"}),
            )
            .as_deref(),
            Some("high"),
        );
        assert_eq!(
            requested_override(
                &[preference],
                "codex/1.0",
                "magpie/claude-model",
                &AppType::Claude,
                "/v1/messages",
                &json!({"model":"claude-model"}),
            ),
            None,
        );
    }

    #[test]
    fn leaves_explicit_effort_and_non_reasoning_models_untouched() {
        let preference = MagpieAgentEffortPreference {
            agent_id: "plugged-claude".into(),
            model_prefix: "".into(),
            user_agent_prefixes: vec!["Claude-Code/".into()],
            models: vec![MagpieEffortModel {
                id: "text-model".into(),
                reasoning: false,
                efforts: Vec::new(),
            }],
            effort: "high".into(),
        };
        assert_eq!(
            requested_override(
                std::slice::from_ref(&preference),
                "Claude-Code/2.1",
                "text-model",
                &AppType::Claude,
                "/v1/messages",
                &json!({"model":"text-model", "reasoning_effort":"low"}),
            ),
            None,
        );
        assert_eq!(
            requested_override(
                &[preference],
                "Claude-Code/2.1",
                "text-model",
                &AppType::Claude,
                "/v1/messages",
                &json!({"model":"text-model"}),
            ),
            None,
        );
    }

    #[test]
    fn preserves_anthropic_disabled_and_explicit_effort_fields() {
        let preference = MagpieAgentEffortPreference {
            agent_id: "plugged-claude".into(),
            model_prefix: "".into(),
            user_agent_prefixes: vec!["Claude-Code/".into()],
            models: vec![MagpieEffortModel {
                id: "claude-model".into(),
                reasoning: true,
                efforts: vec!["low".into(), "high".into()],
            }],
            effort: "high".into(),
        };
        let preferences = [preference];
        for request in [
            json!({"model":"claude-model", "thinking":{"type":"disabled"}}),
            json!({"model":"claude-model", "output_config":{"effort":"low"}}),
            json!({"model":"claude-model", "thinking":{"type":"enabled", "budget_tokens":4096}}),
        ] {
            assert_eq!(
                requested_override(
                    &preferences,
                    "Claude-Code/2.1",
                    "claude-model",
                    &AppType::Claude,
                    "/v1/messages",
                    &request,
                ),
                None,
                "explicit Anthropic request fields must retain priority: {request}"
            );
        }
    }

    #[test]
    fn fits_effort_to_a_model_that_only_declares_none() {
        let preference = MagpieAgentEffortPreference {
            agent_id: "agent-x".into(),
            model_prefix: "".into(),
            user_agent_prefixes: vec!["agent-x/".into()],
            models: vec![MagpieEffortModel {
                id: "none-only".into(),
                reasoning: true,
                efforts: vec!["none".into()],
            }],
            effort: "high".into(),
        };
        assert_eq!(
            requested_override(
                &[preference],
                "agent-x/1.0",
                "none-only",
                &AppType::Codex,
                "/v1/responses",
                &json!({"model":"none-only"}),
            )
            .as_deref(),
            Some("none"),
        );
    }

    #[test]
    fn distinguishes_antigravity_default_budget_from_an_explicit_model_effort() {
        let preference = MagpieAgentEffortPreference {
            agent_id: "agy-plugin".into(),
            model_prefix: "magpie/".into(),
            user_agent_prefixes: vec!["agy/".into()],
            models: vec![MagpieEffortModel {
                id: "gemini-4-hydrogen".into(),
                reasoning: true,
                efforts: vec!["low".into(), "high".into(), "xhigh".into()],
            }],
            effort: "xhigh".into(),
        };
        let prefs = [preference];
        assert_eq!(
            requested_override(
                &prefs,
                "agy/1.0",
                "magpie/gemini-4-hydrogen",
                &AppType::Agy,
                "/v1beta/models/gemini-4-hydrogen:streamGenerateContent",
                &json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":-1}}}),
            )
            .as_deref(),
            Some("xhigh"),
        );
        assert_eq!(
            requested_override(
                &prefs,
                "agy/1.0",
                "magpie/gemini-4-hydrogen",
                &AppType::Agy,
                "/v1beta/models/gemini-4-hydrogen:streamGenerateContent",
                &json!({"generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH"}}}),
            ),
            None,
        );
    }

    #[test]
    fn applies_effort_in_each_supported_client_protocol() {
        let mut claude = json!({"model":"claude-model", "max_tokens":12000});
        apply_override(
            &AppType::Claude,
            "/v1/messages",
            &mut claude,
            "claude-model",
            "high",
            &[],
        );
        assert_eq!(claude["thinking"]["type"], "enabled");
        assert_eq!(claude["thinking"]["budget_tokens"], 11_999);

        let mut adaptive = json!({"model":"claude-model", "thinking":{"type":"adaptive"}});
        apply_override(
            &AppType::Claude,
            "/v1/messages",
            &mut adaptive,
            "claude-model",
            "high",
            &[],
        );
        assert_eq!(adaptive["output_config"]["effort"], "high");

        let mut disabled = json!({"model":"claude-model", "thinking":{"type":"disabled"}});
        apply_override(
            &AppType::Claude,
            "/v1/messages",
            &mut disabled,
            "claude-model",
            "high",
            &[],
        );
        assert_eq!(disabled["thinking"]["type"], "enabled");

        let mut codex = json!({"model":"codex-model"});
        apply_override(
            &AppType::Codex,
            "/v1/responses",
            &mut codex,
            "codex-model",
            "xhigh",
            &[],
        );
        assert_eq!(codex["reasoning"]["effort"], "xhigh");

        let mut gemini = json!({"model":"gemini-4-model"});
        apply_override(
            &AppType::Gemini,
            "/v1beta/models/gemini-4-model:generateContent",
            &mut gemini,
            "gemini-4-model",
            "none",
            &[],
        );
        assert_eq!(
            gemini["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "LOW"
        );
        let mut gemini_minimal = json!({"model":"gemini-4-model"});
        apply_override(
            &AppType::Gemini,
            "/v1beta/models/gemini-4-model:generateContent",
            &mut gemini_minimal,
            "gemini-4-model",
            "minimal",
            &[],
        );
        assert_eq!(
            gemini_minimal["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MINIMAL"
        );

        let mut gemini_xhigh = json!({"model":"gemini-4-hydrogen"});
        apply_override(
            &AppType::Gemini,
            "/v1beta/models/gemini-4-hydrogen:generateContent",
            &mut gemini_xhigh,
            "gemini-4-hydrogen",
            "xhigh",
            &["high".into(), "xhigh".into()],
        );
        assert_eq!(
            gemini_xhigh["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "XHIGH"
        );

        let mut gemini25_pro = json!({"model":"gemini-2.5-pro"});
        apply_override(
            &AppType::Gemini,
            "/v1beta/models/gemini-2.5-pro:generateContent",
            &mut gemini25_pro,
            "gemini-2.5-pro",
            "high",
            &[],
        );
        assert_eq!(
            gemini25_pro["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            24_000
        );

        let mut gemini25_flash = json!({"model":"gemini-2.5-flash"});
        apply_override(
            &AppType::Gemini,
            "/v1beta/models/gemini-2.5-flash:generateContent",
            &mut gemini25_flash,
            "gemini-2.5-flash",
            "xhigh",
            &[],
        );
        assert_eq!(
            gemini25_flash["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            24_576
        );
    }
}
