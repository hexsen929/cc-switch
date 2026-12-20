use super::*;
use crate::{proxy::gateway_auth::PeerAddr, test_support::TestHome, Database};
use axum::{
    body::{to_bytes, Body},
    extract::Request,
    http::StatusCode,
};
use futures::FutureExt;
use http_body_util::BodyExt;
use serde_json::Value;
use serial_test::serial;
use std::sync::Arc;

fn enable() {
    settings::set_mailbox_config(MailboxConfig {
        enabled: true,
        ..Default::default()
    })
    .unwrap();
}

fn request(message: Value) -> Request {
    Request::builder()
        .method("POST")
        .uri(MCP_PATH)
        .extension(PeerAddr("127.0.0.1:1234".parse().unwrap()))
        .header("user-agent", "codex/fixture")
        .body(Body::from(message.to_string()))
        .unwrap()
}

async fn rpc(method: &str, params: Value) -> Value {
    let res = handle_mcp(request(
        json!({"jsonrpc":"2.0","method":method,"id":7,"params":params}),
    ))
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn call(name: &str, args: Value) -> Value {
    let reply = rpc("tools/call", json!({"name":name,"arguments":args})).await;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let content: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reply["result"]["structuredContent"], content);
    content
}

#[test]
fn loopback_endpoint_respects_the_actual_listener() {
    for (host, expected) in [
        ("localhost", "127.0.0.1"),
        ("0.0.0.0", "127.0.0.1"),
        ("::", "[::1]"),
        ("[::1]", "[::1]"),
    ] {
        assert_eq!(
            endpoint(host, 1234),
            Some(format!("http://{expected}:1234{MCP_PATH}"))
        );
    }
    assert_eq!(endpoint("192.168.1.2", 1234), None);
}

#[tokio::test]
#[serial]
async fn off_by_default_and_rejects_lan_browser_and_missing_peer() {
    let _home = TestHome::new();
    assert_eq!(
        handle_mcp(request(json!({}))).await.status(),
        StatusCode::NOT_FOUND
    );
    enable();
    let mut lan = request(json!({}));
    lan.extensions_mut()
        .insert(PeerAddr("192.168.1.2:123".parse().unwrap()));
    let mut browser = request(json!({}));
    browser
        .headers_mut()
        .insert("origin", "https://example.org".parse().unwrap());
    let mut missing = request(json!({}));
    missing.extensions_mut().remove::<PeerAddr>();
    let mut keyed = request(json!({}));
    keyed
        .headers_mut()
        .insert("authorization", "Bearer fixture".parse().unwrap());
    for req in [lan, browser, missing, keyed] {
        assert_eq!(handle_mcp(req).await.status(), StatusCode::FORBIDDEN);
    }
    assert!(!storage::path().exists());
}

#[tokio::test]
#[serial]
async fn validates_tool_arguments_and_enforces_the_saved_policy() {
    let _home = TestHome::new();
    let mut old = settings::get_settings();
    enable();
    old.mailbox.enabled = false;
    settings::update_general_settings(old).unwrap();
    assert!(settings::gateway_mcp_enabled());
    assert_eq!(
        rpc("tools/list", json!({})).await["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    for args in [
        json!({"channel":"../test","text":"no"}),
        json!({"channel":"test","text":" "}),
        json!({"channel":"test","text":"a".repeat(storage::TEXT_BYTES+1)}),
        json!({"channel":"test","folder":"relative","text":"no"}),
        json!({"channel":"test","text":"no","reply_to":0}),
        json!({"channel":"test","text":"no","since":1}),
    ] {
        assert_eq!(
            rpc("tools/call", json!({"name":"post","arguments":args})).await["error"]["code"],
            -32602
        );
    }
    let mut policy = settings::mailbox_config();
    policy.disabled_tools.insert("post".into());
    settings::set_mailbox_config(policy).unwrap();
    let listed = rpc("tools/list", json!({})).await;
    assert!(!listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["name"] == "post"));
    assert_eq!(
        rpc(
            "tools/call",
            json!({"name":"post","arguments":{"channel":"team","text":"no"}})
        )
        .await["error"]["code"],
        -32602
    );
    assert!(!storage::path().exists());
}

#[tokio::test]
#[serial]
async fn folder_scope_paging_replies_deletion_and_monotonic_cursors() {
    let home = TestHome::new();
    enable();
    let folder = home.path().join("repo");
    let posted = call(
        "post",
        json!({"channel":"Team","text":"one","folder":folder,"as":"reviewer"}),
    )
    .await;
    let first = posted["id"].as_i64().unwrap();
    let bad = rpc("tools/call",json!({"name":"post","arguments":{"channel":"team","text":"wrong folder","reply_to":first}})).await;
    assert_eq!(bad["result"]["isError"], true);
    assert_eq!(
        call("list_channels", json!({})).await["channels"],
        json!([])
    );
    assert_eq!(
        call("list_channels", json!({"folder":folder})).await["channels"][0]["name"],
        "team"
    );
    let second = call(
        "post",
        json!({"channel":"team","text":"two","folder":folder,"reply_to":first}),
    )
    .await;
    let page = call(
        "read",
        json!({"channel":"team","folder":folder,"since":0,"limit":1}),
    )
    .await;
    assert_eq!(page["messages"][0]["agent"], "codex");
    assert_eq!(page["messages"][0]["as"], "reviewer");
    assert_eq!(page["more"], true);
    assert_eq!(page["next"], first);
    let latest = call("read", json!({"channel":"team","folder":folder,"limit":1})).await;
    assert_eq!(latest["messages"][0]["reply_to"], first);
    assert_eq!(latest["has_older"], true);
    let dir = folder.to_string_lossy().into_owned();
    let last = second["id"].as_i64().unwrap();
    assert_eq!(
        delete_mailbox_messages(dir.clone(), "team".into(), Some(first), last)
            .await
            .unwrap(),
        1
    );
    let third = call(
        "post",
        json!({"channel":"team","text":"new post","folder":folder}),
    )
    .await;
    assert_eq!(
        delete_mailbox_messages(dir.clone(), "team".into(), None, last)
            .await
            .unwrap(),
        1
    );
    let kept = read_mailbox_channel(dir.clone(), "team".into(), None)
        .await
        .unwrap();
    assert_eq!(kept.messages.len(), 1);
    assert_eq!(kept.messages[0].text, "new post");
    assert_eq!(kept.next, third["id"].as_i64().unwrap());
    delete_mailbox_messages(dir, "team".into(), None, kept.next)
        .await
        .unwrap();
    assert!(list_mailbox_channels().await.unwrap().is_empty());
    let new = call(
        "post",
        json!({"channel":"team","text":"again","folder":folder}),
    )
    .await;
    assert!(new["id"].as_i64().unwrap() > kept.next);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(storage::path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[tokio::test]
#[serial]
async fn project_alias_shares_messages_across_worktrees_and_keeps_projects_separate() {
    let _home = TestHome::new();
    enable();
    let listed = rpc("tools/list", json!({})).await;
    let post_tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "post")
        .unwrap();
    assert!(post_tool["inputSchema"]["properties"]["project"].is_object());
    assert!(post_tool["inputSchema"]["properties"]["folder"].is_object());

    let first = call(
        "post",
        json!({"channel":"handoff","project":"Cc-Switch","text":"from first worktree"}),
    )
    .await;
    let first_id = first["id"].as_i64().unwrap();
    let reply = call(
        "post",
        json!({"channel":"handoff","project":"cc-switch","text":"from second worktree","reply_to":first_id}),
    )
    .await;
    let shared = call(
        "read",
        json!({"channel":"handoff","project":"CC-SWITCH","since":0}),
    )
    .await;
    assert_eq!(shared["messages"].as_array().unwrap().len(), 2);
    assert_eq!(shared["messages"][1]["reply_to"], first_id);
    assert_eq!(reply["folder"], "project:cc-switch");
    assert_eq!(
        call("list_channels", json!({"project":"cc-switch"})).await["channels"][0]["folder"],
        "project:cc-switch"
    );

    let isolated = call(
        "read",
        json!({"channel":"handoff","project":"another-project","since":0}),
    )
    .await;
    assert_eq!(isolated["messages"], json!([]));
    assert_eq!(
        rpc(
            "tools/call",
            json!({"name":"post","arguments":{"channel":"handoff","folder":"/repo","project":"cc-switch","text":"ambiguous"}}),
        )
        .await["error"]["code"],
        -32602
    );
}

#[tokio::test]
#[serial]
async fn wait_allows_concurrent_posts_and_times_out_without_replaying() {
    let _home = TestHome::new();
    enable();
    let waiter = call("wait", json!({"channel":"jobs","since":0,"timeout":5}));
    let poster = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        call("post", json!({"channel":"jobs","text":"finished"})).await
    };
    let (result, post) = tokio::join!(waiter, poster);
    assert_eq!(result["messages"][0]["text"], "finished");
    let empty = call("wait", json!({"channel":"jobs","timeout":1})).await;
    assert_eq!(empty["messages"], json!([]));
    assert_eq!(empty["next"], post["id"]);
}

#[tokio::test]
#[serial]
async fn expired_messages_and_oldest_bytes_are_pruned() {
    let _home = TestHome::new();
    enable();
    storage::run(None, |db| {
        let scope = Scope {
            folder: String::new(),
            channel: "team".into(),
        };
        for _ in 0..65 {
            scope.post(
                db,
                storage::Message {
                    text: "x".repeat(storage::TEXT_BYTES),
                    ..Default::default()
                },
            )?;
        }
        let count: i64 = db.query_row("SELECT count(*) FROM messages", [], |row| row.get(0))?;
        assert!(count > 0 && count < 65);
        db.execute("UPDATE messages SET created=0", [])?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(list_mailbox_channels().await.unwrap().is_empty());
}

#[test]
#[serial]
fn installation_uses_normal_codex_sync_and_leaves_other_clients_untouched() {
    let home = TestHome::new();
    let state = AppState::new(Arc::new(Database::memory().unwrap()));
    std::fs::create_dir_all(home.path().join(".codex")).unwrap();
    std::fs::create_dir_all(home.path().join(".gemini")).unwrap();
    let gemini = home.path().join(".gemini/settings.json");
    std::fs::write(&gemini, "{}").unwrap();
    let url = endpoint("0.0.0.0", 15721).unwrap();
    install(&state, url.clone(), vec!["codex".into()]).unwrap();
    let config = std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap();
    let config: toml::Table = toml::from_str(&config).unwrap();
    assert_eq!(
        config["mcp_servers"][ID]["url"].as_str(),
        Some(url.as_str())
    );
    assert_eq!(std::fs::read_to_string(gemini).unwrap(), "{}");
    let mut entry = state.db.get_all_mcp_servers().unwrap()[ID].clone();
    entry.server = json!({"command":"my-original-command"});
    state.db.save_mcp_server(&entry).unwrap();
    assert!(install(&state, url, vec!["codex".into()]).is_err());
    assert_eq!(
        state.db.get_all_mcp_servers().unwrap()[ID].server,
        entry.server
    );
}

fn streamed_wait_request(id: Value, token: Option<Value>, accept: &str, args: Value) -> Request {
    let mut params = json!({"name":"wait","arguments":args});
    if let Some(token) = token {
        params["_meta"] = json!({"progressToken":token});
    }
    let mut request =
        request(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params}));
    request
        .headers_mut()
        .insert("accept", accept.parse().unwrap());
    request
}

async fn response_json(response: axum::response::Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("application/json"));
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
#[serial]
async fn wait_schema_and_numeric_strings_keep_the_integer_bounds() {
    let _home = TestHome::new();
    enable();
    let listed = rpc("tools/list", json!({})).await;
    let wait = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "wait")
        .unwrap();
    let timeout = &wait["inputSchema"]["properties"]["timeout"];
    assert_eq!(timeout["type"], "integer");
    assert_eq!(timeout["default"], 30);
    assert_eq!(timeout["minimum"], 1);
    assert_eq!(timeout["maximum"], 300);

    let first = call("post", json!({"channel":"numeric","text":"first"})).await;
    let first_id = first["id"].as_i64().unwrap();
    call(
        "post",
        json!({"channel":"numeric","text":"reply","reply_to":first_id.to_string()}),
    )
    .await;
    let page = call(
        "read",
        json!({"channel":"numeric","since":first_id.to_string(),"limit":"1"}),
    )
    .await;
    assert_eq!(page["messages"].as_array().unwrap().len(), 1);
    assert_eq!(page["messages"][0]["reply_to"], first_id);
    for timeout in [json!(300), json!("300")] {
        let page = call(
            "wait",
            json!({"channel":"numeric","since":"0","limit":"1","timeout":timeout}),
        )
        .await;
        assert_eq!(page["messages"][0]["id"], first_id);
    }

    for (name, args) in [
        ("wait", json!({"channel":"numeric","since":0,"timeout":301})),
        (
            "wait",
            json!({"channel":"numeric","since":0,"timeout":"301"}),
        ),
        ("wait", json!({"channel":"numeric","since":0,"timeout":"0"})),
        (
            "wait",
            json!({"channel":"numeric","since":0,"timeout":"-1"}),
        ),
        (
            "wait",
            json!({"channel":"numeric","since":0,"timeout":"1.5"}),
        ),
        (
            "wait",
            json!({"channel":"numeric","since":0,"timeout":true}),
        ),
        ("read", json!({"channel":"numeric","since":"-1"})),
        (
            "read",
            json!({"channel":"numeric","since":"9223372036854775808"}),
        ),
        ("read", json!({"channel":"numeric","limit":"201"})),
        ("read", json!({"channel":"numeric","limit":"0"})),
        (
            "read",
            json!({"channel":"numeric","limit":"18446744073709551616"}),
        ),
        (
            "post",
            json!({"channel":"numeric","text":"bad","reply_to":"0"}),
        ),
        (
            "post",
            json!({"channel":"numeric","text":"bad","reply_to":"not-a-number"}),
        ),
    ] {
        let result = rpc("tools/call", json!({"name":name,"arguments":args})).await;
        assert_eq!(result["error"]["code"], -32602, "{name}: {args}");
        assert!(result.get("result").is_none());
    }
}

#[tokio::test]
#[serial]
async fn mailbox_results_expose_structured_content_only_for_success() {
    let _home = TestHome::new();
    enable();
    let posted = call("post", json!({"channel":"structured","text":"one"})).await;
    call("list_channels", json!({})).await;
    call("read", json!({"channel":"structured","since":0})).await;
    call(
        "wait",
        json!({"channel":"structured","since":0,"timeout":300}),
    )
    .await;
    let invalid_reply = rpc(
        "tools/call",
        json!({"name":"post","arguments":{
            "channel":"another-channel","text":"wrong scope","reply_to":posted["id"]
        }}),
    )
    .await;
    assert_eq!(invalid_reply["result"]["isError"], true);
    assert!(invalid_reply["result"].get("structuredContent").is_none());
}

#[tokio::test]
#[serial]
async fn wait_uses_json_without_an_accepted_event_stream_and_valid_progress_token() {
    let _home = TestHome::new();
    enable();
    call("post", json!({"channel":"fallback","text":"already here"})).await;
    for (token, accept) in [
        (None, "application/json,text/event-stream"),
        (Some(json!(null)), "application/json,text/event-stream"),
        (Some(json!(true)), "application/json,text/event-stream"),
        (
            Some(json!({"token":1})),
            "application/json,text/event-stream",
        ),
        (Some(json!([1])), "application/json,text/event-stream"),
        (Some(json!(1.5)), "application/json,text/event-stream"),
        (Some(json!("progress")), "application/json"),
        (
            Some(json!("progress")),
            "application/json,text/event-stream;q=0",
        ),
        (Some(json!("progress")), "text/event-streaming"),
    ] {
        let response = handle_mcp(streamed_wait_request(
            json!("fallback-request"),
            token,
            accept,
            json!({"channel":"fallback","since":0,"timeout":300}),
        ))
        .await;
        let result = response_json(response).await;
        assert_eq!(result["id"], "fallback-request");
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(
            result["result"]["structuredContent"]["messages"][0]["text"],
            "already here"
        );
    }
    let mut read_request = request(json!({
        "jsonrpc":"2.0", "id":"read-with-progress", "method":"tools/call",
        "params":{"name":"read", "arguments":{"channel":"fallback","since":0}, "_meta":{"progressToken":"read-token"}}
    }));
    read_request.headers_mut().insert(
        "accept",
        "application/json,text/event-stream".parse().unwrap(),
    );
    let result = response_json(handle_mcp(read_request).await).await;
    assert_eq!(result["id"], "read-with-progress");
    assert_eq!(result["result"]["isError"], false);
}

#[tokio::test]
#[serial]
async fn event_stream_negotiation_does_not_bypass_access_or_argument_validation() {
    let _home = TestHome::new();
    enable();
    let make = || {
        streamed_wait_request(
            json!(42),
            Some(json!("protected")),
            "application/json,text/event-stream",
            json!({"channel":"protected","timeout":300}),
        )
    };
    let mut lan = make();
    lan.extensions_mut()
        .insert(PeerAddr("192.168.1.2:456".parse().unwrap()));
    let mut browser = make();
    browser
        .headers_mut()
        .insert("origin", "https://example.test".parse().unwrap());
    let mut keyed = make();
    keyed
        .headers_mut()
        .insert("authorization", "Bearer fixture".parse().unwrap());
    let mut missing_peer = make();
    missing_peer.extensions_mut().remove::<PeerAddr>();
    for request in [lan, browser, keyed, missing_peer] {
        let response = handle_mcp(request).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!response
            .headers()
            .get("content-type")
            .is_some_and(|header| header
                .to_str()
                .is_ok_and(|value| value.starts_with("text/event-stream"))));
    }
    assert!(!storage::path().exists());

    let invalid = handle_mcp(streamed_wait_request(
        json!(42),
        Some(json!("bad")),
        "application/json,text/event-stream",
        json!({"channel":"protected","timeout":301}),
    ))
    .await;
    assert_eq!(response_json(invalid).await["error"]["code"], -32602);
    let mut policy = settings::mailbox_config();
    policy.disabled_tools.insert("wait".into());
    settings::set_mailbox_config(policy).unwrap();
    assert_eq!(
        response_json(handle_mcp(make()).await).await["error"]["code"],
        -32602
    );
}

// A single poll advances the response stream without letting a paused Tokio
// clock jump to the next timer while SQLite's blocking worker is still running.
fn ready_sse_messages(body: &mut Body, pending: &mut Vec<u8>) -> Vec<Value> {
    while let Some(frame) = body.frame().now_or_never() {
        let Some(frame) = frame else { break };
        let bytes = frame.unwrap().into_data().expect("SSE data frame");
        pending.extend_from_slice(&bytes);
    }
    let mut messages = Vec::new();
    while let Some(end) = pending.windows(2).position(|bytes| bytes == b"\n\n") {
        let frame: Vec<u8> = pending.drain(..end + 2).collect();
        let frame = std::str::from_utf8(&frame).unwrap();
        let event = frame
            .lines()
            .find_map(|line| line.strip_prefix("event:"))
            .map(str::trim);
        let data = frame
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() {
            continue;
        }
        assert_eq!(event, Some("message"), "{frame}");
        messages.push(serde_json::from_str(&data).unwrap());
    }
    messages
}

fn assert_sse_response(response: &axum::response::Response) {
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
}

#[tokio::test]
#[serial]
async fn wait_sse_reports_two_timed_progress_events_then_one_final_result() {
    let _home = TestHome::new();
    enable();
    // Finish the initial SQLite setup under the real clock. Each stream then
    // starts from the same existing message and waits for a new one.
    let first = call(
        "post",
        json!({"channel":"progress","project":"stream-test","text":"before wait"}),
    )
    .await;
    for (token, request_id) in [
        (json!("reader-中文"), json!("request-string")),
        (json!(29), json!(91)),
    ] {
        let since = call(
            "read",
            json!({"channel":"progress","project":"stream-test","limit":1}),
        )
        .await["next"]
            .clone();
        assert!(since.as_i64().unwrap() >= first["id"].as_i64().unwrap());
        let response = handle_mcp(streamed_wait_request(
            request_id.clone(),
            Some(token.clone()),
            "application/json, text/event-stream;q=0.8",
            json!({"channel":"progress","project":"stream-test","since":since,"timeout":300}),
        ))
        .await;
        assert_sse_response(&response);
        let mut body = response.into_body();
        let mut pending = Vec::new();

        tokio::time::pause();
        assert!(ready_sse_messages(&mut body, &mut pending).is_empty());
        tokio::time::advance(Duration::from_secs(14)).await;
        tokio::task::yield_now().await;
        assert!(
            ready_sse_messages(&mut body, &mut pending).is_empty(),
            "the first heartbeat must not be sent early"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        let frame = body.frame().await.unwrap().unwrap();
        pending.extend_from_slice(&frame.into_data().unwrap());
        let first = ready_sse_messages(&mut body, &mut pending);
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0]["method"], "notifications/progress");
        assert!(first[0].get("id").is_none());
        assert_eq!(first[0]["params"]["progressToken"], token);
        assert_eq!(first[0]["params"]["progress"], 15);
        assert_eq!(first[0]["params"]["total"], 300);
        assert!(!first[0]["params"]["message"].as_str().unwrap().is_empty());

        tokio::time::advance(Duration::from_secs(15)).await;
        tokio::task::yield_now().await;
        let frame = body.frame().await.unwrap().unwrap();
        pending.extend_from_slice(&frame.into_data().unwrap());
        let second = ready_sse_messages(&mut body, &mut pending);
        assert_eq!(second.len(), 1, "{second:?}");
        assert_eq!(second[0]["method"], "notifications/progress");
        assert_eq!(second[0]["params"]["progressToken"], token);
        assert_eq!(second[0]["params"]["progress"], 30);
        assert!(
            second[0]["params"]["progress"].as_u64().unwrap()
                > first[0]["params"]["progress"].as_u64().unwrap()
        );
        assert_eq!(second[0]["params"]["total"], 300);
        // Stop virtual-time advancement before awaiting SQLite operations.
        tokio::time::resume();

        let posted = call(
            "post",
            json!({"channel":"progress","project":"stream-test","text":"finished"}),
        )
        .await;
        let tail = tokio::time::timeout(Duration::from_secs(5), to_bytes(body, 1024 * 1024))
            .await
            .unwrap()
            .unwrap();
        pending.extend_from_slice(&tail);
        let mut complete_body = Body::empty();
        let final_messages = ready_sse_messages(&mut complete_body, &mut pending);
        assert_eq!(final_messages.len(), 1, "{final_messages:?}");
        let result = &final_messages[0];
        assert_eq!(result["jsonrpc"], "2.0");
        assert_eq!(result["id"], request_id);
        assert!(result.get("method").is_none());
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(
            result["result"]["structuredContent"]["messages"][0]["id"],
            posted["id"]
        );
        assert_eq!(
            result["result"]["structuredContent"]["messages"][0]["text"],
            "finished"
        );
        let text: Value =
            serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(result["result"]["structuredContent"], text);
        assert!(pending.is_empty());
    }
}

#[tokio::test]
#[serial]
async fn dropping_a_wait_stream_releases_its_concurrency_permit() {
    let _home = TestHome::new();
    enable();
    let posted = call("post", json!({"channel":"cancel","text":"seed"})).await;
    let mut streams = Vec::new();
    // The limit is twelve waiters. Poll each stream to start its lazy wait
    // future, then leave the HTTP response connected without reading further.
    for id in 0..12 {
        let response = handle_mcp(streamed_wait_request(
            json!(id),
            Some(json!(id)),
            "application/json,text/event-stream",
            json!({"channel":"cancel","since":posted["id"],"timeout":300}),
        ))
        .await;
        assert_sse_response(&response);
        let mut body = response.into_body();
        let mut pending = Vec::new();
        assert!(ready_sse_messages(&mut body, &mut pending).is_empty());
        streams.push(body);
    }
    let response = handle_mcp(streamed_wait_request(
        json!("full"),
        Some(json!("full")),
        "application/json,text/event-stream",
        json!({"channel":"cancel","since":posted["id"],"timeout":300}),
    ))
    .await;
    assert_sse_response(&response);
    let rejected = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(response.into_body(), 1024 * 1024),
    )
    .await
    .unwrap()
    .unwrap();
    let mut pending = rejected.to_vec();
    let mut empty = Body::empty();
    let messages = ready_sse_messages(&mut empty, &mut pending);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["id"], "full");
    assert_eq!(messages[0]["result"]["isError"], true);
    assert!(messages[0]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Too many waiting agents"));
    assert!(messages[0]["result"].get("structuredContent").is_none());

    drop(streams.pop());
    let response = handle_mcp(streamed_wait_request(
        json!("replacement"),
        Some(json!("replacement")),
        "application/json,text/event-stream",
        json!({"channel":"cancel","since":0,"timeout":300}),
    ))
    .await;
    assert_sse_response(&response);
    let completed = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(response.into_body(), 1024 * 1024),
    )
    .await
    .unwrap()
    .unwrap();
    let mut pending = completed.to_vec();
    let messages = ready_sse_messages(&mut empty, &mut pending);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["id"], "replacement");
    assert_eq!(messages[0]["result"]["isError"], false);
    assert_eq!(
        messages[0]["result"]["structuredContent"]["messages"][0]["id"],
        posted["id"]
    );
    drop(streams);
}

#[tokio::test]
#[serial]
async fn an_active_wait_observes_service_and_tool_disable_changes() {
    let _home = TestHome::new();
    for disable_service in [true, false] {
        enable();
        let posted = call("post", json!({"channel":"policy-change","text":"seed"})).await;
        let response = handle_mcp(streamed_wait_request(
            json!("policy-change"),
            Some(json!("policy")),
            "application/json,text/event-stream",
            json!({"channel":"policy-change","since":posted["id"],"timeout":300}),
        ))
        .await;
        assert_sse_response(&response);
        let mut body = response.into_body();
        let mut pending = Vec::new();
        assert!(ready_sse_messages(&mut body, &mut pending).is_empty());
        let mut policy = settings::mailbox_config();
        if disable_service {
            policy.enabled = false;
        } else {
            policy.disabled_tools.insert("wait".into());
        }
        settings::set_mailbox_config(policy).unwrap();
        CHANGED.notify_waiters();
        let tail = tokio::time::timeout(Duration::from_secs(5), to_bytes(body, 1024 * 1024))
            .await
            .unwrap()
            .unwrap();
        pending.extend_from_slice(&tail);
        let mut empty = Body::empty();
        let messages = ready_sse_messages(&mut empty, &mut pending);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0]["id"], "policy-change");
        assert_eq!(messages[0]["result"]["isError"], true);
        assert!(messages[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Mailbox disabled"));
        assert!(messages[0]["result"].get("structuredContent").is_none());
    }
}
