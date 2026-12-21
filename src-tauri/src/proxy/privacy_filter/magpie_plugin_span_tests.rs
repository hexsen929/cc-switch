use super::{
    collect_request_texts, redact_request_body_with_plugin_spans, Placeholders, ReversibleMask,
};
use crate::proxy::magpie_privacy_manager::PluginPrivacySpan;
use serde_json::json;
use std::collections::HashMap;

#[test]
fn selected_plugin_categories_only_redact_user_text_leaves() {
    let mut body = json!({
        "model": "model-identifier",
        "messages": [
            {"role": "user", "content": "My name is Alice"},
            {"role": "assistant", "content": "Alice said hello"}
        ],
        "tools": [{"name":"AliceTool"}]
    });
    let mut spans = HashMap::new();
    spans.insert(
        "My name is Alice".to_owned(),
        vec![PluginPrivacySpan {
            start: 11,
            end: 16,
            placeholder: "[person]".into(),
        }],
    );
    let count = redact_request_body_with_plugin_spans(
        &mut body,
        Placeholders::for_language("en"),
        false,
        &spans,
    );
    assert_eq!(count, 1);
    assert_eq!(body["messages"][0]["content"], "My name is [person]");
    assert_eq!(body["messages"][1]["content"], "Alice said hello");
    assert_eq!(body["model"], "model-identifier");
    assert_eq!(body["tools"][0]["name"], "AliceTool");
}

#[test]
fn plugin_span_placeholders_can_be_restored_when_reversible_mode_is_enabled() {
    let mask = ReversibleMask::new();
    let mut body = json!({"messages":[{"role":"user","content":"My name is Alice"}]});
    let mut spans = HashMap::new();
    spans.insert(
        "My name is Alice".to_owned(),
        vec![PluginPrivacySpan {
            start: 11,
            end: 16,
            placeholder: "[person]".into(),
        }],
    );
    mask.redact_request_body_with_plugin_spans(
        &mut body,
        Placeholders::for_language("en"),
        false,
        &spans,
    )
    .unwrap();
    assert_eq!(body["messages"][0]["content"], "My name is [person]");
    assert_eq!(mask.restore_text("[person]").unwrap(), "Alice");
}

#[test]
fn plugin_inputs_match_supported_plain_text_and_tool_result_scope() {
    let body = json!({
        "system":"instructions",
        "messages":[
            {"role":"user","content":"question"},
            {"role":"assistant","content":"private thought"},
            {"role":"tool","content":"tool result"}
        ],
        "tools":[{"name":"schema-only"}]
    });
    assert_eq!(
        collect_request_texts(&body, false),
        vec!["instructions", "question"]
    );
    assert_eq!(
        collect_request_texts(&body, true),
        vec!["instructions", "question", "tool result"]
    );
}
