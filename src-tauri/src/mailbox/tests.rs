use super::*;
use crate::{proxy::gateway_auth::PeerAddr, test_support::TestHome, Database};
use axum::{
    body::{to_bytes, Body},
    extract::Request,
    http::StatusCode,
};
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
    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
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
