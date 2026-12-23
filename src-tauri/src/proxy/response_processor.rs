//! 响应处理器模块
//!
//! 统一处理流式和非流式 API 响应

use super::{
    content_encoding::{decompress_body_with_limit, get_content_encoding, DecompressError},
    forwarder::ActiveConnectionGuard,
    handler_config::{StreamUsageEventFilter, UsageParserConfig},
    handler_context::{RequestContext, StreamingTimeoutConfig},
    hyper_client::{ProxyResponse, MAX_RESPONSE_BODY_BYTES},
    server::ProxyState,
    sse::{bounded_sse_chunks, strip_sse_field, SseBuffer},
    usage::parser::TokenUsage,
    ProxyError,
};
use crate::database::PRICING_SOURCE_REQUEST;
use axum::http::{header::HeaderMap, HeaderName};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::stream::{Stream, StreamExt};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};
use tokio::sync::Mutex;

// ============================================================================
// 响应头处理
// ============================================================================

/// RFC 2616 / RFC 7230 中定义的不应被代理继续转发的响应头。
const HOP_BY_HOP_RESPONSE_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

/// 移除响应侧 hop-by-hop 头，以及 `Connection` 中点名的扩展头。
pub(crate) fn strip_hop_by_hop_response_headers(headers: &mut HeaderMap) {
    let connection_listed_headers: Vec<HeaderName> = headers
        .get_all(axum::http::header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .filter_map(|name| HeaderName::from_bytes(name.as_bytes()).ok())
        .collect();

    for name in HOP_BY_HOP_RESPONSE_HEADERS {
        headers.remove(*name);
    }

    for name in connection_listed_headers {
        headers.remove(name);
    }
}

/// 移除在重建响应体后会失真的实体头。
pub(crate) fn strip_entity_headers_for_rebuilt_body(headers: &mut HeaderMap) {
    headers.remove(axum::http::header::CONTENT_ENCODING);
    headers.remove(axum::http::header::CONTENT_LENGTH);
    headers.remove(axum::http::header::TRANSFER_ENCODING);
}

/// 读取响应体并在需要时解压，确保 headers 与返回 body 一致。
///
/// `body_timeout`: 整包超时。当非零时用 `tokio::time::timeout` 包住 `.bytes()` 调用，
/// 防止上游发完响应头后卡住 body 导致请求永远挂住。
/// 传入 `Duration::ZERO` 表示不启用超时（故障转移关闭时）。
pub(crate) async fn read_decoded_body(
    response: ProxyResponse,
    tag: &str,
    body_timeout: Duration,
) -> Result<(HeaderMap, http::StatusCode, Bytes), ProxyError> {
    let mut headers = response.headers().clone();
    let status = response.status();
    let bytes_future = response.bytes_with_limit(MAX_RESPONSE_BODY_BYTES);
    let raw_bytes = if body_timeout.is_zero() {
        bytes_future.await?
    } else {
        tokio::time::timeout(body_timeout, bytes_future)
            .await
            .map_err(|_| {
                ProxyError::Timeout(format!(
                    "响应体读取超时: {}s（上游发完响应头后 body 未到达）",
                    body_timeout.as_secs()
                ))
            })??
    };

    log::debug!(
        "[{tag}] 已接收上游响应体: status={}, bytes={}, headers={}",
        status.as_u16(),
        raw_bytes.len(),
        format_headers(&headers)
    );

    let mut body_bytes = raw_bytes.clone();
    let mut decoded = false;

    if let Some(encoding) = get_content_encoding(&headers) {
        log::debug!("[{tag}] 解压非流式响应: content-encoding={encoding}");
        match decompress_body_with_limit(&encoding, &raw_bytes, MAX_RESPONSE_BODY_BYTES) {
            Ok(Some(decompressed)) => {
                // 解码器在预算耗尽处即截停，此处必然 ≤ MAX_RESPONSE_BODY_BYTES
                body_bytes = Bytes::from(decompressed);
                decoded = true;
            }
            // 不支持的编码：原样透传且保留 content-encoding 头，
            // 让下游诊断/客户端知道这仍是压缩字节
            Ok(None) => {}
            Err(DecompressError::TooLarge { .. }) => {
                return Err(ProxyError::ResponseBodyTooLarge(MAX_RESPONSE_BODY_BYTES));
            }
            Err(DecompressError::Io(e)) => {
                log::warn!("[{tag}] 解压失败 ({encoding}): {e}，使用原始数据");
            }
        }
    }

    if decoded {
        strip_entity_headers_for_rebuilt_body(&mut headers);
    }

    Ok((headers, status, body_bytes))
}

// ============================================================================
// 公共接口
// ============================================================================

/// 检测响应是否为 SSE 流式响应
///
/// 上游标了 `text/event-stream` 就是流；客户端要的是流（`request_is_stream`）、
/// 上游 2xx 却完全不带 Content-Type 时也按流处理。chatgpt.com 的 Codex
/// Responses 回包就不带这个头：当成整包读会把实时输出攒到回合结束才一次性
/// 交给客户端，SSE 文本按 JSON 解析失败，用量记成 0（会话日志导入随之去重
/// 不上，同一回合出现两行）。只认“缺头”，不认任意非 JSON：网关忽略
/// `stream: true`、回一个标成 `text/plain` 的 JSON 时，仍按整包解析用量。
#[inline]
pub fn is_sse_response(response: &ProxyResponse, request_is_stream: bool) -> bool {
    response.is_sse()
        || (request_is_stream
            && response.status().is_success()
            && response.content_type().is_none())
}

fn prepare_streaming_headers(
    headers: &HeaderMap,
    timeout_config: &mut StreamingTimeoutConfig,
) -> HeaderMap {
    let mut headers = headers.clone();
    strip_hop_by_hop_response_headers(&mut headers);
    // A compressed passthrough is an opaque byte stream. Injecting plain SSE comments
    // would corrupt it; preserve its encoding and length until streaming decoding exists.
    if get_content_encoding(&headers).is_some() {
        timeout_config.keepalive_secs = 0;
        timeout_config.loop_guard = false;
    }
    if timeout_config.keepalive_secs > 0 {
        headers.remove(axum::http::header::CONTENT_LENGTH);
    }
    headers
}

/// 处理流式响应
pub async fn handle_streaming(
    response: ProxyResponse,
    ctx: &RequestContext,
    state: &ProxyState,
    parser_config: &UsageParserConfig,
    connection_guard: Option<ActiveConnectionGuard>,
) -> Response {
    let (response, terminal_hook) = response.take_success_terminal_hook();
    let status = response.status();
    log::debug!(
        "[{}] 已接收上游流式响应: status={}, headers={}",
        ctx.tag,
        status.as_u16(),
        format_headers(response.headers())
    );
    // 检查流式响应是否被压缩（SSE 通常不压缩，如果压缩则 SSE 解析会失败）
    let stream_content_encoding = get_content_encoding(response.headers());
    if let Some(encoding) = stream_content_encoding.as_deref() {
        log::warn!(
            "[{}] 流式响应含 content-encoding={encoding}，SSE 解析可能失败。\
             上游在 accept-encoding 透传后压缩了 SSE 流；model 回写对该流跳过。",
            ctx.tag
        );
    }

    let mut timeout_config = ctx.streaming_timeout_config();
    let mut response_headers = prepare_streaming_headers(response.headers(), &mut timeout_config);

    // Claude /v1/messages 透传：把响应 model 回写为客户端请求 model。rewrite 会改变
    // SSE 字节数，必须剥掉 Content-Length 等实体头，否则下游按旧长度截断/挂起。
    // 压缩流的字节不是明文 SSE，按 UTF-8 事件边界重写会产出带 content-encoding 的
    // 损坏文本；此时退回原样透传，而不是重写。
    let force_response_model = if status.is_success() && stream_content_encoding.is_none() {
        super::model_mapper::force_response_model_for_request(&ctx.app_type, &ctx.request_model)
            .map(str::to_string)
    } else {
        None
    };
    let strip_magpie_search = ctx.strip_magpie_search_cards && stream_content_encoding.is_none();
    if force_response_model.is_some() || strip_magpie_search {
        strip_entity_headers_for_rebuilt_body(&mut response_headers);
    }

    let mut builder = axum::response::Response::builder().status(status);

    // 复制响应头
    for (key, value) in &response_headers {
        builder = builder.header(key, value);
    }

    // 创建字节流
    let stream = strip_magpie_search_sse(response.bytes_stream(), strip_magpie_search);

    // 创建使用量收集器；关闭 usage logging 时不要在流式热路径上解析每个 SSE event。
    let usage_collector = create_usage_collector(ctx, state, status.as_u16(), parser_config);

    // 创建带日志、超时与可选 model 回写的透传流
    let logged_stream = create_logged_passthrough_stream_with_model_rewrite(
        stream,
        ctx.tag,
        usage_collector,
        timeout_config,
        connection_guard,
        terminal_hook,
        force_response_model,
    );

    let body = axum::body::Body::from_stream(logged_stream);
    match builder.body(body) {
        Ok(resp) => resp,
        Err(e) => {
            log::error!("[{}] 构建流式响应失败: {e}", ctx.tag);
            ProxyError::Internal(format!("Failed to build streaming response: {e}")).into_response()
        }
    }
}

async fn run_magpie_response_hooks(
    ctx: &RequestContext,
    status: http::StatusCode,
    mut reply: Option<Value>,
    finish: bool,
    allow_middleware_rewrite: bool,
) -> Option<Value> {
    if ctx.magpie_gateway_runs.is_empty() {
        return reply;
    }
    for run in &ctx.magpie_gateway_runs {
        if let Some(current_reply) = reply.clone() {
            let context = serde_json::json!({
                "status": status.as_u16(),
                "success": status.is_success(),
                "protocol": ctx.app_type.as_str(),
                "model": ctx.outbound_model.as_deref().unwrap_or(&ctx.request_model),
                "session": ctx.session_id,
                "agent": ctx.app_type_str,
                "request": ctx.magpie_gateway_request.as_ref().filter(|request| {
                    serde_json::to_vec(request)
                        .is_ok_and(|bytes| bytes.len() <= 1024 * 1024)
                }),
            });
            if let Ok(Ok(result)) = tokio::time::timeout(
                // Magpie async gateway hooks allow up to 30s per plugin.
                // Middleware itself has a shorter 5s response-hook deadline.
                Duration::from_secs(31),
                run.host.call(
                    "plugin.gateway.onResponse",
                    serde_json::json!({
                        "requestId": run.request_id,
                        "payload": current_reply,
                        "context": context,
                    }),
                ),
            )
            .await
            {
                if allow_middleware_rewrite {
                    if let Some(results) = result.get("results").and_then(Value::as_array) {
                        if let Some(current_reply) = reply.as_mut() {
                            apply_magpie_middleware_response_results(current_reply, results);
                        }
                    }
                }
            }
        }
        if finish {
            let _ = tokio::time::timeout(
                Duration::from_secs(1),
                run.host.call(
                    "plugin.gateway.finish",
                    serde_json::json!({ "requestId": run.request_id }),
                ),
            )
            .await;
        }
    }
    reply
}

fn apply_magpie_middleware_response_results(body: &mut Value, results: &[Value]) -> bool {
    let mut changed = false;
    for hook_result in results {
        if hook_result.get("kind").and_then(Value::as_str) != Some("middleware")
            || hook_result.get("defined").and_then(Value::as_bool) != Some(true)
        {
            continue;
        }
        let Some(value) = hook_result.get("value").filter(|value| value.is_object()) else {
            continue;
        };
        if serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= 4 * 1024 * 1024) {
            changed |= value != body;
            *body = value.clone();
        }
    }
    changed
}

/// 处理非流式响应
pub async fn handle_non_streaming(
    response: ProxyResponse,
    ctx: &RequestContext,
    state: &ProxyState,
    parser_config: &UsageParserConfig,
    // guard 在函数 scope 内持有，整包响应读取完成后随函数返回一并 drop
    _connection_guard: Option<ActiveConnectionGuard>,
) -> Result<Response, ProxyError> {
    let (response, mut terminal_hook) = response.take_success_terminal_hook();
    let middleware_response_eligible = {
        let headers = response.headers();
        let uncompressed = headers
            .get(http::header::CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| value.eq_ignore_ascii_case("identity"));
        let json = headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("json"));
        uncompressed && json
    };
    // 整包超时：仅在故障转移开启且配置值非零时生效
    let body_timeout =
        if ctx.app_config.auto_failover_enabled && ctx.app_config.non_streaming_timeout > 0 {
            Duration::from_secs(ctx.app_config.non_streaming_timeout as u64)
        } else {
            Duration::ZERO
        };
    let (mut response_headers, status, mut body_bytes) =
        match read_decoded_body(response, ctx.tag, body_timeout).await {
            Ok(decoded) => decoded,
            Err(error) => {
                run_magpie_response_hooks(ctx, http::StatusCode::BAD_GATEWAY, None, true, false)
                    .await;
                return Err(error);
            }
        };
    if ctx.strip_magpie_search_cards {
        let (cleaned, changed) = strip_magpie_search_json_body(body_bytes);
        body_bytes = cleaned;
        if changed {
            strip_entity_headers_for_rebuilt_body(&mut response_headers);
        }
    }
    if terminal_hook.is_some()
        && status.is_success()
        && terminal_json_response_succeeded(&body_bytes)
    {
        if let Some(hook) = terminal_hook.take() {
            hook().await;
        }
    }
    strip_hop_by_hop_response_headers(&mut response_headers);

    log::debug!(
        "[{}] 上游响应体已接收: bytes={} (content omitted)",
        ctx.tag,
        body_bytes.len()
    );

    // Gateway quotas still need usage when optional diagnostic logging is off.
    if usage_collection_enabled(state, ctx.gateway_key_id.as_deref()) {
        if let Ok(json_value) = serde_json::from_slice::<Value>(&body_bytes) {
            // 解析使用量
            if let Some(usage) = (parser_config.response_parser)(&json_value) {
                // 归因优先级：usage 解析出的模型 → 响应 model 字段 → 映射后的出站
                // 模型（路由接管真值）→ 客户端请求模型。空字符串视为缺失。
                let model = usage
                    .model
                    .clone()
                    .filter(|m| !m.is_empty())
                    .or_else(|| {
                        json_value
                            .get("model")
                            .and_then(|m| m.as_str())
                            .filter(|m| !m.is_empty())
                            .map(str::to_string)
                    })
                    .or_else(|| ctx.outbound_model.clone())
                    .unwrap_or_else(|| ctx.request_model.clone());

                spawn_log_usage(
                    state,
                    ctx,
                    super::usage::codex_pricing::response_tier(&json_value)
                        .unwrap_or(ctx.requested_fast),
                    usage,
                    &model,
                    &ctx.request_model,
                    status.as_u16(),
                    false,
                );
            } else {
                let model = json_value
                    .get("model")
                    .and_then(|m| m.as_str())
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
                    .or_else(|| ctx.outbound_model.clone())
                    .unwrap_or_else(|| ctx.request_model.clone());
                spawn_log_usage(
                    state,
                    ctx,
                    false,
                    TokenUsage::default(),
                    &model,
                    &ctx.request_model,
                    status.as_u16(),
                    false,
                );
                log::debug!(
                    "[{}] 未能解析 usage 信息，跳过记录",
                    parser_config.app_type_str
                );
            }
        } else {
            log::debug!(
                "[{}] <<< 响应 (非 JSON): {} bytes",
                ctx.tag,
                body_bytes.len()
            );
            spawn_log_usage(
                state,
                ctx,
                false,
                TokenUsage::default(),
                ctx.outbound_model.as_deref().unwrap_or(&ctx.request_model),
                &ctx.request_model,
                status.as_u16(),
                false,
            );
        }
    } else {
        log::debug!("[{}] usage logging 已关闭，跳过非流式 usage 解析", ctx.tag);
    }

    // Claude /v1/messages 透传：在 usage 解析之后把响应 model 写回客户端请求模型，
    // 避免 Claude Code 因 message.model 与本轮请求 model 不一致而剥离带 signature 的 thinking。
    let mut body_bytes = body_bytes;
    if status.is_success() && get_content_encoding(&response_headers).is_none() {
        if let Some(client_model) =
            super::model_mapper::force_response_model_for_request(&ctx.app_type, &ctx.request_model)
        {
            if let Ok(mut json_value) = serde_json::from_slice::<Value>(&body_bytes) {
                if super::model_mapper::rewrite_anthropic_response_model(
                    &mut json_value,
                    client_model,
                ) {
                    match serde_json::to_vec(&json_value) {
                        Ok(rewritten) => {
                            log::debug!(
                                "[{}] response model rewritten to client request model={}",
                                ctx.tag,
                                client_model
                            );
                            body_bytes = Bytes::from(rewritten);
                            strip_entity_headers_for_rebuilt_body(&mut response_headers);
                        }
                        Err(e) => {
                            log::warn!(
                                "[{}] failed to serialize rewritten response model body: {e}",
                                ctx.tag
                            );
                        }
                    }
                }
            }
        }
    }

    if !ctx.magpie_gateway_runs.is_empty() {
        let reply = serde_json::from_slice::<Value>(&body_bytes).ok();
        let reply = reply.filter(|reply| {
            serde_json::to_vec(reply).is_ok_and(|bytes| bytes.len() <= 1024 * 1024)
        });
        let rewritten = run_magpie_response_hooks(
            ctx,
            status,
            reply.clone(),
            true,
            middleware_response_eligible,
        )
        .await;
        if middleware_response_eligible && rewritten != reply {
            if let Some(rewritten) = rewritten {
                match serde_json::to_vec(&rewritten) {
                    Ok(bytes) if bytes.len() <= 4 * 1024 * 1024 => {
                        body_bytes = Bytes::from(bytes);
                        strip_entity_headers_for_rebuilt_body(&mut response_headers);
                    }
                    Ok(_) => log::warn!(
                        "[{}] Magpie middleware response exceeds 4 MiB; keeping original response",
                        ctx.tag
                    ),
                    Err(error) => log::warn!(
                        "[{}] Could not serialize Magpie middleware response: {error}",
                        ctx.tag
                    ),
                }
            }
        }
    }

    // 构建响应
    let mut builder = axum::response::Response::builder().status(status);
    for (key, value) in response_headers.iter() {
        builder = builder.header(key, value);
    }

    let body = axum::body::Body::from(body_bytes);
    builder.body(body).map_err(|e| {
        log::error!("[{}] 构建响应失败: {e}", ctx.tag);
        ProxyError::Internal(format!("Failed to build response: {e}"))
    })
}

/// 通用响应处理入口
///
/// 根据响应类型自动选择流式或非流式处理
pub async fn process_response(
    response: ProxyResponse,
    ctx: &RequestContext,
    state: &ProxyState,
    parser_config: &UsageParserConfig,
    request_is_stream: bool,
    connection_guard: Option<ActiveConnectionGuard>,
) -> Result<Response, ProxyError> {
    let response = if is_sse_response(&response, request_is_stream) {
        let response =
            handle_streaming(response, ctx, state, parser_config, connection_guard).await;
        if ctx.magpie_gateway_runs.is_empty() {
            Ok(response)
        } else {
            let status = response.status();
            Ok(finish_magpie_runs_after_stream(
                response,
                ctx.magpie_gateway_runs.clone(),
                serde_json::json!({
                    "status": status.as_u16(),
                    "success": status.is_success(),
                    "protocol": ctx.app_type.as_str(),
                    "model": ctx.outbound_model.as_deref().unwrap_or(&ctx.request_model),
                    "session": ctx.session_id,
                    "agent": ctx.app_type_str,
                    "streaming": true,
                    "request": ctx.magpie_gateway_request.as_ref().filter(|request| {
                        serde_json::to_vec(request)
                            .is_ok_and(|bytes| bytes.len() <= 1024 * 1024)
                    }),
                }),
            ))
        }
    } else {
        handle_non_streaming(response, ctx, state, parser_config, connection_guard).await
    }?;
    ctx.restore_response(response)
}

fn find_sse_frame_boundary_bytes(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut at = 0;
    while at < bytes.len() {
        let first_end = match bytes[at] {
            b'\n' => at + 1,
            b'\r' if bytes.get(at + 1) == Some(&b'\n') => at + 2,
            b'\r' => at + 1,
            _ => {
                at += 1;
                continue;
            }
        };
        if first_end == bytes.len() {
            return None;
        }
        let second_end = match bytes[first_end] {
            b'\n' => first_end + 1,
            b'\r' if bytes.get(first_end + 1) == Some(&b'\n') => first_end + 2,
            b'\r' => first_end + 1,
            _ => {
                at = first_end;
                continue;
            }
        };
        return Some((at, second_end));
    }
    None
}

/// Remove Magpie's private Chat stream card extension while preserving all
/// unrelated SSE bytes, including their original line endings.
fn strip_magpie_search_sse_frame(frame: &[u8]) -> Option<Vec<u8>> {
    let Ok(text) = std::str::from_utf8(frame) else {
        return Some(frame.to_vec());
    };
    let data = text
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect::<Vec<_>>();
    if data.is_empty() {
        return Some(frame.to_vec());
    }
    let Ok(mut value) = serde_json::from_str::<Value>(&data.join("\n")) else {
        return Some(frame.to_vec());
    };
    let Some(object) = value.as_object_mut() else {
        return Some(frame.to_vec());
    };
    if object.remove("magpie_search").is_none() {
        return Some(frame.to_vec());
    }
    let has_choices = value
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| !choices.is_empty());
    let has_usage = value.get("usage").is_some_and(|usage| !usage.is_null());
    let has_error = value.get("error").is_some_and(|error| !error.is_null());
    if !has_choices && !has_usage && !has_error {
        return None;
    }

    let mut metadata = Vec::new();
    for line in text.lines() {
        if !line.starts_with("data:") {
            metadata.push(line);
        }
    }
    let mut output = metadata.join("\n");
    if !output.is_empty() {
        output.push('\n');
    }
    output.push_str("data: ");
    output.push_str(&serde_json::to_string(&value).unwrap_or_default());
    Some(output.into_bytes())
}

fn strip_magpie_search_json_body(body: Bytes) -> (Bytes, bool) {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return (body, false);
    };
    let Some(object) = value.as_object_mut() else {
        return (body, false);
    };
    if object.remove("magpie_search").is_none() {
        return (body, false);
    }
    let cleaned = serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body);
    (cleaned, true)
}

fn strip_magpie_search_sse(
    stream: impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    enabled: bool,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send {
    async_stream::stream! {
        tokio::pin!(stream);
        let mut pending = Vec::<u8>::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(bytes) => {
                    if !enabled {
                        yield Ok(bytes);
                        continue;
                    }
                    pending.extend_from_slice(&bytes);
                    while let Some((frame_end, delimiter_end)) = find_sse_frame_boundary_bytes(&pending) {
                        let delimiter = pending[frame_end..delimiter_end].to_vec();
                        let frame = pending.drain(..frame_end).collect::<Vec<_>>();
                        let _ = pending.drain(..delimiter_end - frame_end);
                        if let Some(mut sanitized) = strip_magpie_search_sse_frame(&frame) {
                            sanitized.extend_from_slice(&delimiter);
                            yield Ok(Bytes::from(sanitized));
                        }
                    }
                    if pending.len() > MAX_PENDING_SSE_BYTES {
                        // Preserve oversized/undelimited upstream data and let
                        // the normal response path enforce its own SSE budget.
                        yield Ok(Bytes::from(std::mem::take(&mut pending)));
                    }
                }
                Err(error) => {
                    if !enabled {
                        yield Err(error);
                        return;
                    }
                    if !pending.is_empty() {
                        yield Ok(Bytes::from(std::mem::take(&mut pending)));
                    }
                    yield Err(error);
                    return;
                }
            }
        }
        if enabled && !pending.is_empty() {
            if let Some(frame) = strip_magpie_search_sse_frame(&pending) {
                yield Ok(Bytes::from(frame));
            }
        }
    }
}

fn finish_magpie_runs_after_stream(
    response: Response,
    runs: Vec<super::handler_context::MagpieGatewayRun>,
    base_context: Value,
) -> Response {
    if runs.is_empty() {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    parts.headers.remove(http::header::CONTENT_LENGTH);
    let status = parts.status;
    let stream = async_stream::stream! {
        let mut incoming = body.into_data_stream();
        let mut pending = Vec::<u8>::new();
        let mut context = base_context;
        let mut completed_reply = MagpieStreamReply::default();
        context["status"] = serde_json::json!(status.as_u16());
        context["success"] = serde_json::json!(status.is_success());
        while let Some(item) = incoming.next().await {
            match item {
                Ok(bytes) => {
                    pending.extend_from_slice(&bytes);
                    while let Some((end, next)) = sse_frame_boundary(&pending) {
                        let frame = pending.drain(..end).collect::<Vec<_>>();
                        let _separator = pending.drain(..next - end).collect::<Vec<_>>();
                        if let Some(frame) = magpie_event_frame(frame, &runs, &context).await {
                            completed_reply.observe(&frame);
                            let mut output = frame;
                            output.extend_from_slice(b"\n\n");
                            yield Ok::<Bytes, std::io::Error>(Bytes::from(output));
                        }
                    }
                    if pending.len() > 64 * 1024 {
                        // An oversized/undelimited event is passed through rather
                        // than buffered without bound or handed to a plugin.
                        completed_reply.truncated = true;
                        yield Ok::<Bytes, std::io::Error>(Bytes::from(std::mem::take(&mut pending)));
                    }
                },
                Err(error) => {
                    context["success"] = serde_json::Value::Bool(false);
                    yield Err(std::io::Error::other(error.to_string()));
                },
            }
        }
        if !pending.is_empty() {
            completed_reply.truncated = true;
            yield Ok::<Bytes, std::io::Error>(Bytes::from(std::mem::take(&mut pending)));
        }
        let reply = completed_reply.into_value();
        for run in runs {
            let _ = tokio::time::timeout(
                Duration::from_secs(31),
                run.host.call(
                    "plugin.gateway.onResponse",
                    serde_json::json!({
                        "requestId":run.request_id,
                        "payload":reply.clone(),
                        "context":context.clone(),
                    }),
                ),
            )
            .await;
            let _ = run.host.call("plugin.gateway.finish", serde_json::json!({ "requestId": run.request_id })).await;
        }
    };
    Response::from_parts(parts, axum::body::Body::from_stream(stream))
}

const MAX_MAGPIE_STREAM_REPLY_BYTES: usize = 512 * 1024;
const MAX_MAGPIE_STREAM_REPLY_EVENTS: usize = 128;

/// Bounded completion data for Magpie's asynchronous `onResponse` hook.
/// OpenAI Responses streams expose the exact completed response object. Other
/// SSE dialects receive the parsed client-facing event sequence, capped by
/// both bytes and event count.
#[derive(Default)]
struct MagpieStreamReply {
    events: Vec<Value>,
    bytes: usize,
    completed: Option<Value>,
    truncated: bool,
}

impl MagpieStreamReply {
    fn observe(&mut self, frame: &[u8]) {
        let Ok(text) = std::str::from_utf8(frame) else {
            self.truncated = true;
            return;
        };
        let data = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .collect::<Vec<_>>();
        if data.is_empty() {
            return;
        }
        let joined = data.join("\n");
        if joined.trim() == "[DONE]" {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(&joined) else {
            self.truncated = true;
            return;
        };
        if !value.is_object() {
            self.truncated = true;
            return;
        }
        let serialized = match serde_json::to_vec(&value) {
            Ok(serialized) => serialized,
            Err(_) => {
                self.truncated = true;
                return;
            }
        };
        if value.get("type").and_then(Value::as_str) == Some("response.completed") {
            if let Some(response) = value.get("response").filter(|value| value.is_object()) {
                if serde_json::to_vec(response)
                    .is_ok_and(|bytes| bytes.len() <= MAX_MAGPIE_STREAM_REPLY_BYTES)
                {
                    self.completed = Some(response.clone());
                } else {
                    self.truncated = true;
                }
            }
        }
        if self.events.len() >= MAX_MAGPIE_STREAM_REPLY_EVENTS
            || self.bytes.saturating_add(serialized.len()) > MAX_MAGPIE_STREAM_REPLY_BYTES
        {
            self.truncated = true;
            return;
        }
        self.bytes += serialized.len();
        self.events.push(value);
    }

    fn into_value(self) -> Value {
        if let Some(completed) = self.completed {
            return completed;
        }
        serde_json::json!({
            "type": "magpie.stream",
            "events": self.events,
            "truncated": self.truncated,
        })
    }
}

fn sse_frame_boundary(bytes: &[u8]) -> Option<(usize, usize)> {
    for index in 0..bytes.len().saturating_sub(1) {
        if bytes[index..].starts_with(b"\n\n") {
            return Some((index, index + 2));
        }
        if bytes[index..].starts_with(b"\r\n\r\n") {
            return Some((index, index + 4));
        }
    }
    None
}

async fn magpie_event_frame(
    frame: Vec<u8>,
    runs: &[super::handler_context::MagpieGatewayRun],
    base_context: &Value,
) -> Option<Vec<u8>> {
    let text = String::from_utf8(frame.clone()).ok()?;
    let mut event_name = "message".to_owned();
    let mut data_lines = Vec::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("event:") {
            event_name = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("data:") {
            data_lines.push(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    if data_lines.is_empty() {
        return Some(frame);
    }
    let Ok(mut payload) = serde_json::from_str::<Value>(&data_lines.join("\n")) else {
        return Some(frame);
    };
    if !payload.is_object() {
        return Some(frame);
    }
    let mut drop_event = false;
    let mut changed = false;
    for run in runs {
        let mut context = base_context.clone();
        context["event"] = Value::String(event_name.clone());
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            run.host.call(
                "plugin.gateway.onEvent",
                serde_json::json!({
                    "requestId":run.request_id,
                    "payload":payload,
                    "context":context,
                }),
            ),
        )
        .await;
        let Ok(Ok(result)) = result else { continue };
        let Some(results) = result.get("results").and_then(Value::as_array) else {
            continue;
        };
        for result in results {
            if result.get("defined").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(value) = result.get("value") else {
                continue;
            };
            if value.is_null() {
                drop_event = true;
                break;
            }
            if value.is_object()
                && serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= 64 * 1024)
            {
                changed |= value != &payload;
                payload = value.clone();
            }
        }
        if drop_event {
            break;
        }
    }
    if drop_event {
        return None;
    }
    if !changed {
        return Some(frame);
    }
    let serialized = serde_json::to_string(&payload).ok()?;
    let mut output = String::new();
    for line in text.lines() {
        if line.starts_with("data:") {
            continue;
        }
        output.push_str(line);
        output.push('\n');
    }
    output.push_str("data: ");
    output.push_str(&serialized);
    Some(output.into_bytes())
}

// ============================================================================
// SSE 使用量收集器
// ============================================================================

const MAX_HEAD_USAGE_EVENTS: usize = 32;
const MAX_TAIL_USAGE_EVENTS: usize = 256;
const MAX_PENDING_SSE_BYTES: usize = 64 * 1024 * 1024;

type UsageCallbackWithTiming = Arc<dyn Fn(Vec<Value>, Option<u64>) + Send + Sync + 'static>;

#[derive(Default)]
struct CollectedSseEvents {
    head: Vec<Value>,
    tail: VecDeque<Value>,
    dropped: usize,
}

impl CollectedSseEvents {
    fn push(&mut self, event: Value) {
        if self.head.len() < MAX_HEAD_USAGE_EVENTS {
            self.head.push(event);
            return;
        }
        if self.tail.len() == MAX_TAIL_USAGE_EVENTS {
            self.tail.pop_front();
            self.dropped += 1;
        }
        self.tail.push_back(event);
    }

    fn into_vec(self) -> Vec<Value> {
        let mut events = self.head;
        events.extend(self.tail);
        events
    }
}

/// SSE 使用量收集器
#[derive(Clone)]
pub struct SseUsageCollector {
    inner: Arc<SseUsageCollectorInner>,
}

struct SseUsageCollectorInner {
    events: Mutex<CollectedSseEvents>,
    first_output_time: OnceLock<std::time::Instant>,
    start_time: std::time::Instant,
    on_complete: UsageCallbackWithTiming,
    should_collect: Option<StreamUsageEventFilter>,
    /// 观察的流是不是转换层合成的（上游格式与客户端格式不同）。
    converted_stream: bool,
    finished: AtomicBool,
}

impl SseUsageCollector {
    /// 创建使用量收集器；`should_collect` 用来在 hot path 跳过与 usage 无关的事件。
    pub fn new(
        start_time: std::time::Instant,
        should_collect: Option<StreamUsageEventFilter>,
        callback: impl Fn(Vec<Value>, Option<u64>) + Send + Sync + 'static,
    ) -> Self {
        Self::build(start_time, should_collect, false, callback)
    }

    /// 观察转换层合成的流时用它（例如 OpenAI Chat 上游转成 Anthropic 给 Claude Code）。
    ///
    /// 转换器只在拿到可见内容时才合成内容帧：上游先做隐藏推理时，合成流里第一个
    /// 内容帧要等推理结束、正文开始才出现，而输出 token（分子）仍含全部推理 token。
    /// 按内容帧算首字会把推理时间扣出生成窗口，速度虚高好几倍。所以转换流沿用
    /// 「第一个非元数据事件」的计时，推理时间留在分母里。
    pub fn new_for_converted_stream(
        start_time: std::time::Instant,
        should_collect: Option<StreamUsageEventFilter>,
        callback: impl Fn(Vec<Value>, Option<u64>) + Send + Sync + 'static,
    ) -> Self {
        Self::build(start_time, should_collect, true, callback)
    }

    fn build(
        start_time: std::time::Instant,
        should_collect: Option<StreamUsageEventFilter>,
        converted_stream: bool,
        callback: impl Fn(Vec<Value>, Option<u64>) + Send + Sync + 'static,
    ) -> Self {
        let on_complete: UsageCallbackWithTiming = Arc::new(callback);
        Self {
            inner: Arc::new(SseUsageCollectorInner {
                events: Mutex::new(CollectedSseEvents::default()),
                first_output_time: OnceLock::new(),
                start_time,
                on_complete,
                should_collect,
                converted_stream,
                finished: AtomicBool::new(false),
            }),
        }
    }

    pub fn should_collect(&self, data: &str) -> bool {
        self.inner
            .should_collect
            .map(|filter| filter(data))
            .unwrap_or(true)
    }

    /// 观察一行 SSE data，记下首个输出事件的时间（`first_token_ms`）。
    ///
    /// 必须对每一行 data 调用，不能只看 usage 过滤器收下的事件：过滤器只挑带
    /// usage 的事件，上游的开头事件不带 usage 时，首个被收下的就是结尾的
    /// completed，生成时长被压到几毫秒，TPS 随之虚高。
    pub fn observe_data(&self, event_name: Option<&str>, data: &str) {
        if self.inner.first_output_time.get().is_some() {
            return;
        }
        let starts_output = if self.inner.converted_stream {
            sse_data_is_non_metadata_event(event_name, data)
        } else {
            sse_data_starts_output(event_name, data)
        };
        if starts_output {
            let _ = self.inner.first_output_time.set(std::time::Instant::now());
        }
    }

    /// 推送 SSE 事件
    pub async fn push(&self, event: Value) {
        let mut events = self.inner.events.lock().await;
        events.push(event);
    }

    /// 完成收集并触发回调
    pub async fn finish(&self) {
        if self.inner.finished.swap(true, Ordering::SeqCst) {
            return;
        }

        let collected = {
            let mut guard = self.inner.events.lock().await;
            std::mem::take(&mut *guard)
        };
        if collected.dropped > 0 {
            log::debug!(
                "SSE usage collector retained {} head + {} tail events (dropped {} middle events)",
                collected.head.len(),
                collected.tail.len(),
                collected.dropped
            );
        }
        let events = collected.into_vec();

        let first_token_ms = self
            .inner
            .first_output_time
            .get()
            .map(|t| (*t - self.inner.start_time).as_millis() as u64);

        (self.inner.on_complete)(events, first_token_ms);
    }
}

/// Observe upstream timing before fork converters buffer their replies to
/// backfill message_start usage. The downstream collector still owns usage and
/// completion; observing timing here neither buffers output nor changes bytes.
pub(crate) fn observe_upstream_timing(
    stream: impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    mut collector: Option<SseUsageCollector>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send {
    async_stream::stream! {
        futures::pin_mut!(stream);
        let mut sse = SseBuffer::with_max_pending_bytes(64 * 1024);
        while let Some(chunk) = stream.next().await {
            if let (Some(current), Ok(bytes)) = (collector.as_ref(), &chunk) {
                for part in bytes.chunks(64 * 1024) {
                    if sse.push_bytes(part).is_err() { break; }
                    while let Some(block) = sse.next_block() {
                        let event = block.lines().filter_map(|line| strip_sse_field(line, "event")).next_back();
                        if let Some(data) = sse_event_data(block) {
                            current.observe_data(event, &data);
                        }
                    }
                    if current.inner.first_output_time.get().is_some() { break; }
                }
                if current.inner.first_output_time.get().is_some() {
                    collector = None;
                    sse = SseBuffer::with_max_pending_bytes(64 * 1024);
                }
            }
            yield chunk;
        }
    }
}

/// 转换流的首字判定：跳过只宣告响应开始或保活的元数据事件，其余非空事件都算
/// （见 [`SseUsageCollector::new_for_converted_stream`]）。Chat Completions / Gemini 的
/// 分块没有事件类型，一律算。
fn sse_data_is_non_metadata_event(event_name: Option<&str>, data: &str) -> bool {
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return false;
    }
    let event_type = match event_name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => name.to_string(),
        None => serde_json::from_str::<Value>(data)
            .ok()
            .and_then(|value| value.get("type")?.as_str().map(str::to_string))
            .unwrap_or_default(),
    };
    !matches!(
        event_type.as_str(),
        "response.created" | "response.in_progress" | "ping" | "keepalive"
    )
}

/// 判断 JSON 值是否包含实际内容（过滤 `null`、`""`、`[]`、`{}`）。
fn json_value_non_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(_) => true,
    }
}

/// 判断一行 SSE data 是否标志着模型开始输出（按协议识别真实内容帧，跳过元数据/空壳帧）：
/// - Anthropic：跳过 `message_start`、`ping`、空 `content_block_start(text)`、`message_delta`/`stop`；
///   在 `content_block_delta` 含非空 `text`/`thinking`/`partial_json`，或 `content_block_start`
///   宣告 `tool_use`/`server_tool_use`/`thinking`/`redacted_thinking`（或含非空 `text`）时触发。
/// - OpenAI Responses：跳过 `response.created`/`in_progress`/`content_part.added`/`completed`/`failed`
///   及 `output_item.added(message)`；在内容/推理/工具参数 delta 非空，或 `output_item.added`
///   为 `function_call`/`custom_tool_call`/`reasoning` 时触发。
/// - OpenAI Chat Completions：跳过空 `choices: []` 与不含 `delta` 的 usage 尾块；
///   保留 `delta.role`（与 `content`/`refusal`/`reasoning_content`/`reasoning`/`tool_calls`/`function_call`
///   并列触发），避免隐藏推理模型在推理前先发 role 首块时把思考耗时扣除、却在 `completion_tokens`
///   中仍计入推理 token 而导致速度虚高（见 #9858）。
/// - Gemini：仅在 `candidates[*].content.parts[*]` 含非空 `text` 或 `functionCall` 时触发。
pub(crate) fn sse_data_starts_output(event_name: Option<&str>, data: &str) -> bool {
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return false;
    };

    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| event_name.map(str::trim).filter(|name| !name.is_empty()))
        .unwrap_or("");

    match event_type {
        // Anthropic Messages SSE
        "content_block_delta" => {
            let Some(delta) = value.get("delta") else {
                return false;
            };
            json_value_non_empty(delta.get("text"))
                || json_value_non_empty(delta.get("thinking"))
                || json_value_non_empty(delta.get("partial_json"))
        }
        "content_block_start" => {
            let Some(block) = value.get("content_block") else {
                return false;
            };
            matches!(
                block.get("type").and_then(Value::as_str),
                Some("tool_use" | "server_tool_use" | "thinking" | "redacted_thinking")
            ) || json_value_non_empty(block.get("text"))
        }
        "message_start" | "message_delta" | "message_stop" | "content_block_stop" | "ping"
        | "keepalive" | "error" => false,

        // OpenAI Responses SSE
        "response.output_text.delta"
        | "response.refusal.delta"
        | "response.reasoning.delta"
        | "response.reasoning_text.delta"
        | "response.reasoning_summary_text.delta"
        | "response.function_call_arguments.delta"
        | "response.custom_tool_call_input.delta" => json_value_non_empty(value.get("delta")),
        "response.output_item.added" => matches!(
            value.pointer("/item/type").and_then(Value::as_str),
            Some("function_call" | "custom_tool_call" | "reasoning")
        ),
        other if other.starts_with("response.") => false,

        // OpenAI Chat Completions & Gemini SSE (and untyped chunks)
        _ => {
            if let Some(choices) = value.get("choices").and_then(Value::as_array) {
                return choices.iter().any(|choice| {
                    let Some(delta) = choice.get("delta") else {
                        return false;
                    };
                    json_value_non_empty(delta.get("role"))
                        || json_value_non_empty(delta.get("content"))
                        || json_value_non_empty(delta.get("refusal"))
                        || json_value_non_empty(delta.get("reasoning_content"))
                        || json_value_non_empty(delta.get("reasoning"))
                        || json_value_non_empty(delta.get("tool_calls"))
                        || json_value_non_empty(delta.get("function_call"))
                });
            }
            if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
                return candidates.iter().any(|candidate| {
                    candidate
                        .pointer("/content/parts")
                        .and_then(Value::as_array)
                        .is_some_and(|parts| {
                            parts.iter().any(|part| {
                                json_value_non_empty(part.get("text"))
                                    || json_value_non_empty(part.get("functionCall"))
                            })
                        })
                });
            }
            false
        }
    }
}

struct SseUsageFinishGuard {
    collector: Option<SseUsageCollector>,
}

impl SseUsageFinishGuard {
    fn new(collector: SseUsageCollector) -> Self {
        Self {
            collector: Some(collector),
        }
    }

    fn disarm(&mut self) {
        self.collector = None;
    }
}

impl Drop for SseUsageFinishGuard {
    fn drop(&mut self) {
        if let Some(collector) = self.collector.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    collector.finish().await;
                });
            } else {
                log::warn!("SSE 用量收尾保护触发时 Tokio runtime 不可用，跳过异步 finish");
            }
        }
    }
}

// ============================================================================
// 内部辅助函数
// ============================================================================

/// 创建使用量收集器
pub(crate) fn create_usage_collector(
    ctx: &RequestContext,
    state: &ProxyState,
    status_code: u16,
    parser_config: &UsageParserConfig,
) -> Option<SseUsageCollector> {
    let collect_usage = usage_collection_enabled(state, ctx.gateway_key_id.as_deref());
    if !collect_usage && ctx.magpie_gateway_runs.is_empty() {
        return None;
    }

    let state = state.clone();
    let provider_id = ctx.provider.id.clone();
    let rates = crate::provider::billing_rates(&ctx.provider);
    let request_model = ctx.request_model.clone();
    let reasoning_effort = ctx.reasoning_effort.clone();
    // 流式事件缺失模型名时的归因兜底：映射后的出站模型（路由接管真值）优先，
    // 其次才是客户端请求别名
    let fallback_model = ctx
        .outbound_model
        .clone()
        .unwrap_or_else(|| ctx.request_model.clone());
    // 用 ctx 的 app_type 而不是 parser_config 的：Claude Desktop 流式透传复用
    // CLAUDE_PARSER_CONFIG（app_type_str="claude"），按 parser_config 记账会把
    // claude-desktop 的行错记到 claude 名下，导致供应商计价覆盖解析不到。
    let app_type_str = ctx.app_type_str;
    let tag = ctx.tag;
    let start_time = ctx.start_time;
    let requested_fast = ctx.requested_fast;
    let stream_parser = parser_config.stream_parser;
    let model_extractor = parser_config.model_extractor;
    let session_id = ctx.session_id.clone();
    // Fork：把本次请求归因到发起它的局域网网关密钥，供 per-key 配额统计。
    let gateway_key_id = ctx.gateway_key_id.clone();
    let diagnostics = ctx.diagnostics.clone();
    let usage_request_id = ctx.usage_request_id.clone();
    let magpie_runs = ctx.magpie_gateway_runs.clone();
    let safe_account_kind = ctx
        .provider
        .meta
        .as_ref()
        .and_then(|meta| meta.auth_binding.as_ref())
        .and_then(|binding| binding.auth_provider.clone());

    Some(SseUsageCollector::new(
        start_time,
        parser_config.stream_event_filter,
        move |events, first_token_ms| {
            let fast = super::usage::codex_pricing::stream_fast(&events, requested_fast);
            let usage = stream_parser(&events);
            let model = model_extractor(&events, &fallback_model);
            let latency_ms = start_time.elapsed().as_millis() as u64;
            let safe_usage_row = serde_json::json!({
                "time": chrono::Utc::now().timestamp(),
                "operation": "chat",
                "agent": app_type_str,
                "provider": provider_id.clone(),
                "account": safe_account_kind.clone(),
                "model": model.clone(),
                "requested": request_model.clone(),
                "served": model.clone(),
                "tokens": {
                    "input": usage.as_ref().map_or(0, |usage| usage.input_tokens),
                    "output": usage.as_ref().map_or(0, |usage| usage.output_tokens),
                    "cacheRead": usage.as_ref().map_or(0, |usage| usage.cache_read_tokens),
                    "cacheCreation": usage.as_ref().map_or(0, |usage| usage.cache_creation_tokens),
                },
                "ms": latency_ms,
                "status": status_code,
                "kind": "stream",
                "rejected": !(200..300).contains(&status_code),
                "tries": 1,
            });
            if !magpie_runs.is_empty() {
                let runs = magpie_runs.clone();
                tokio::spawn(async move {
                    for run in runs {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            run.host.call(
                                "plugin.gateway.usage",
                                serde_json::json!({"row": safe_usage_row}),
                            ),
                        )
                        .await;
                    }
                });
            }
            if let Some(usage) = usage {
                let model = model_extractor(&events, &fallback_model);
                let latency_ms = start_time.elapsed().as_millis() as u64;

                let state = state.clone();
                let provider_id = provider_id.clone();
                let session_id = session_id.clone();
                let request_model = request_model.clone();
                let reasoning_effort = reasoning_effort.clone();
                let outbound_model = fallback_model.clone();
                let gateway_key_id = gateway_key_id.clone();
                let diagnostics = diagnostics.clone();
                let usage_request_id = usage_request_id.clone();

                tokio::spawn(async move {
                    log_usage_internal(
                        &state,
                        &provider_id,
                        rates,
                        fast,
                        app_type_str,
                        &model,
                        &request_model,
                        &outbound_model,
                        reasoning_effort.as_deref(),
                        usage,
                        latency_ms,
                        first_token_ms,
                        true, // is_streaming
                        status_code,
                        Some(session_id),
                        gateway_key_id,
                        diagnostics,
                        usage_request_id,
                    )
                    .await;
                });
            } else {
                let model = model_extractor(&events, &fallback_model);
                let latency_ms = start_time.elapsed().as_millis() as u64;
                let state = state.clone();
                let provider_id = provider_id.clone();
                let session_id = session_id.clone();
                let request_model = request_model.clone();
                let reasoning_effort = reasoning_effort.clone();
                let outbound_model = fallback_model.clone();
                let gateway_key_id = gateway_key_id.clone();
                let diagnostics = diagnostics.clone();
                let usage_request_id = usage_request_id.clone();

                tokio::spawn(async move {
                    log_usage_internal(
                        &state,
                        &provider_id,
                        rates,
                        fast,
                        app_type_str,
                        &model,
                        &request_model,
                        &outbound_model,
                        reasoning_effort.as_deref(),
                        TokenUsage::default(),
                        latency_ms,
                        first_token_ms,
                        true, // is_streaming
                        status_code,
                        Some(session_id),
                        gateway_key_id,
                        diagnostics,
                        usage_request_id,
                    )
                    .await;
                });
                log::debug!("[{tag}] 流式响应缺少 usage 统计，跳过消费记录");
            }
        },
    ))
}

/// 异步记录使用量
#[allow(clippy::too_many_arguments)]
fn spawn_log_usage(
    state: &ProxyState,
    ctx: &RequestContext,
    fast: bool,
    usage: TokenUsage,
    model: &str,
    request_model: &str,
    status_code: u16,
    is_streaming: bool,
) {
    let collect_usage = usage_collection_enabled(state, ctx.gateway_key_id.as_deref());
    if !collect_usage && ctx.magpie_gateway_runs.is_empty() {
        return;
    }

    let state = state.clone();
    let provider_id = ctx.provider.id.clone();
    let rates = crate::provider::billing_rates(&ctx.provider);
    let app_type_str = ctx.app_type_str.to_string();
    let model = model.to_string();
    let request_model = request_model.to_string();
    let reasoning_effort = ctx.reasoning_effort.clone();
    // 「按请求计价」模式的锚点：映射后的出站模型，无映射时等于 request_model
    let outbound_model = ctx
        .outbound_model
        .clone()
        .unwrap_or_else(|| ctx.request_model.clone());
    let latency_ms = ctx.latency_ms();
    let session_id = ctx.session_id.clone();
    let gateway_key_id = ctx.gateway_key_id.clone();
    let diagnostics = ctx.diagnostics.clone();
    let usage_request_id = ctx.usage_request_id.clone();
    let magpie_runs = ctx.magpie_gateway_runs.clone();
    let requested = request_model.clone();
    let served = model.clone();
    let safe_account_kind = ctx
        .provider
        .meta
        .as_ref()
        .and_then(|meta| meta.auth_binding.as_ref())
        .and_then(|binding| binding.auth_provider.clone());
    let safe_usage_row = serde_json::json!({
        "time": chrono::Utc::now().timestamp(),
        "operation": "chat",
        "agent": app_type_str.clone(),
        "provider": provider_id.clone(),
        "account": safe_account_kind,
        "model": served,
        "requested": requested,
        "served": model.clone(),
        "tokens": {
            "input": usage.input_tokens,
            "output": usage.output_tokens,
            "cacheRead": usage.cache_read_tokens,
            "cacheCreation": usage.cache_creation_tokens,
        },
        "ms": latency_ms,
        "status": status_code,
        "kind": if is_streaming { "stream" } else { "request" },
        "rejected": !(200..300).contains(&status_code),
        "tries": 1,
    });

    tokio::spawn(async move {
        if collect_usage {
            log_usage_internal(
                &state,
                &provider_id,
                rates,
                fast,
                &app_type_str,
                &model,
                &request_model,
                &outbound_model,
                reasoning_effort.as_deref(),
                usage,
                latency_ms,
                None,
                is_streaming,
                status_code,
                Some(session_id),
                gateway_key_id,
                diagnostics,
                usage_request_id,
            )
            .await;
        }
        // Magpie's `onUsage` receives a deliberately small allowlist. No
        // request/response body, session ID, request ID, headers, credentials
        // or error text crosses this boundary. The callback runs off the
        // response path and has its own deadline.
        for run in magpie_runs {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                run.host.call(
                    "plugin.gateway.usage",
                    serde_json::json!({ "row": &safe_usage_row }),
                ),
            )
            .await;
        }
    });
}

pub(crate) fn usage_logging_enabled(state: &ProxyState) -> bool {
    state
        .config
        .try_read()
        .map(|config| config.enable_logging)
        .unwrap_or(true)
}

/// Usage parsing is also the input to the durable gateway quota ledger. A
/// gateway request therefore remains collectible while diagnostic request
/// logging is disabled.
pub(crate) fn usage_collection_enabled(state: &ProxyState, gateway_key_id: Option<&str>) -> bool {
    gateway_key_id.is_some() || usage_logging_enabled(state)
}

/// 内部使用量记录函数
///
/// `outbound_model` 是「按请求计价」模式的锚点：实际发往上游的模型
/// （路由接管映射后的真值，无映射时等于 request_model）。该模式的语义是
/// 「按代理发出的请求计价、不信任上游回显」，接管场景下发出的请求模型是
/// 映射后的 Y 而非客户端别名 X，按 X 计价会用错定价表行。
#[allow(clippy::too_many_arguments)]
async fn log_usage_internal(
    state: &ProxyState,
    provider_id: &str,
    rates: crate::provider::BillingRates,
    fast: bool,
    app_type: &str,
    model: &str,
    request_model: &str,
    outbound_model: &str,
    reasoning_effort: Option<&str>,
    usage: TokenUsage,
    latency_ms: u64,
    first_token_ms: Option<u64>,
    is_streaming: bool,
    status_code: u16,
    session_id: Option<String>,
    gateway_key_id: Option<String>,
    diagnostics: Option<super::diagnostics::DiagnosticHandle>,
    request_id: Option<String>,
) {
    use super::usage::logger::UsageLogger;

    let mut diagnostic_logging = usage_logging_enabled(state);
    if !diagnostic_logging && gateway_key_id.is_none() {
        return;
    }
    // Antigravity 的会话日志导入也记这些请求（`agy:<会话>:<步骤>`）。代理这一份只在能用同一个
    // ID 时记（genai 请求的 `labels`，见 `handle_agy`）：同 ID 的两份以代理为准，后到的一方
    // 跳过或替换。openai 请求没有会话标识，对不上，记了就是两遍，成功请求留给会话导入。没有
    // Token 的也不记：记下这个 ID，会话导入就会跳过这一步，把会话里的用量丢掉。
    let request_id = if app_type == crate::app_config::AppType::Agy.as_str() {
        match request_id {
            Some(id) if usage.has_billable_tokens() => id,
            None if gateway_key_id.is_some() && usage.has_billable_tokens() => {
                // OpenAI 没有可与会话导入对齐的 ID，仍须扣除网关密钥配额；只写独立账本，
                // 不再生成一条会与会话导入重复的请求日志。
                diagnostic_logging = false;
                let dedup_scope = super::usage::parser::dedup_scope_for_app(app_type, provider_id);
                usage.dedup_request_id(dedup_scope)
            }
            _ => return,
        }
    } else {
        let dedup_scope = super::usage::parser::dedup_scope_for_app(app_type, provider_id);
        request_id.unwrap_or_else(|| usage.dedup_request_id(dedup_scope))
    };
    if let Some(diagnostics) = diagnostics {
        for &receipt in &diagnostics.intent_receipts {
            let cached = if (200..300).contains(&status_code) {
                usage
                    .cache_read_tokens
                    .saturating_add(usage.cache_creation_tokens)
            } else {
                0
            };
            state.provider_router.smart_intent.observe_usage(
                receipt,
                provider_id,
                outbound_model,
                cached,
            );
        }
        if let Some(ticket) = diagnostics.tray_ticket {
            ticket.usage(&usage, first_token_ms);
        }
        diagnostics.bind(&request_id);
    }

    log::debug!(
        "[{app_type}] 记录请求日志: id={request_id}, provider={provider_id}, model={model}, streaming={is_streaming}, status={status_code}, latency_ms={latency_ms}, first_token_ms={first_token_ms:?}, session={}, input={}, output={}, cache_read={}, cache_creation={}",
        session_id.as_deref().unwrap_or("none"),
        usage.input_tokens,
        usage.output_tokens,
        usage.cache_read_tokens,
        usage.cache_creation_tokens
    );

    // #7818：使用量写入要拿 Database 的单把 std::sync::Mutex<Connection> 并做
    // 磁盘 IO，同步执行会卡住 tokio worker，移到阻塞线程池执行。计费模式
    // 读取走同一把锁，一并移入。
    let db = state.db.clone();
    let provider_id = provider_id.to_string();
    let app_type = app_type.to_string();
    let model = model.to_string();
    let request_model = request_model.to_string();
    let outbound_model = outbound_model.to_string();
    let reasoning_effort = reasoning_effort.map(str::to_owned);
    let write = tokio::task::spawn_blocking(move || {
        let logger = UsageLogger::new(&db)
            .with_diagnostic_logging(diagnostic_logging)
            .with_reasoning_effort(reasoning_effort.as_deref())
            .with_fast(fast);
        let pricing_model_source = logger.resolve_pricing_model_source(&app_type);
        let pricing_model = if pricing_model_source == PRICING_SOURCE_REQUEST {
            outbound_model
        } else {
            model.clone()
        };
        logger.log_with_calculation(
            request_id,
            provider_id,
            rates,
            app_type,
            model,
            request_model,
            pricing_model,
            usage,
            latency_ms,
            first_token_ms,
            status_code,
            session_id,
            None, // provider_type
            is_streaming,
            gateway_key_id,
        )
    });
    if let Err(e) = write.await.unwrap_or_else(|e| {
        Err(crate::error::AppError::Database(format!(
            "usage 记录任务失败: {e}"
        )))
    }) {
        log::warn!("[USG-001] 记录使用量失败: {e}");
    }
}

/// Keep an incomplete event private so comments can only be emitted between events.
/// Bytes are preserved exactly, including UTF-8 characters and mixed CRLF boundaries
/// split across transport chunks. Only scan newly appended bytes.
fn buffer_complete_sse_frames(pending: &mut bytes::BytesMut, bytes: &[u8]) -> Option<Bytes> {
    let start = pending.len();
    pending.extend_from_slice(bytes);
    let end = (start..pending.len()).rev().find_map(|i| {
        let prefix = &pending[..=i];
        (prefix.ends_with(b"\n\n") || prefix.ends_with(b"\n\r\n") || prefix.ends_with(b"\r\n\r\n"))
            .then_some(i + 1)
    })?;
    Some(pending.split_to(end).freeze())
}

/// SSE joins all data fields in one event with a newline. Keep the common
/// single-line case borrowed, and parse a multiline JSON event only once.
fn sse_event_data(block: &str) -> Option<Cow<'_, str>> {
    let mut lines = block
        .lines()
        .filter_map(|line| strip_sse_field(line, "data"));
    let first = lines.next()?;
    let Some(second) = lines.next() else {
        return Some(Cow::Borrowed(first));
    };
    let mut data = String::with_capacity(first.len() + second.len() + 1);
    data.push_str(first);
    data.push('\n');
    data.push_str(second);
    for line in lines {
        data.push('\n');
        data.push_str(line);
    }
    Some(Cow::Owned(data))
}

async fn observe_sse_event(
    collector: Option<&SseUsageCollector>,
    block: &str,
    loop_guard: bool,
    loop_text: &mut String,
    tag: &str,
) -> Result<(), std::io::Error> {
    let event_name = block
        .lines()
        .filter_map(|line| strip_sse_field(line, "event"))
        .next_back();
    let Some(data) = sse_event_data(block) else {
        return Ok(());
    };
    if let Some(collector) = collector {
        collector.observe_data(event_name, &data);
    }
    if data.trim() == "[DONE]" {
        return Ok(());
    }
    let collect_usage = collector.is_some_and(|collector| collector.should_collect(&data));
    let parsed = (collect_usage || loop_guard)
        .then(|| serde_json::from_str::<Value>(&data).ok())
        .flatten();
    let mut collected = false;
    if let Some(value) = parsed {
        if loop_guard {
            let delta = crate::proxy::reliability::extract_text_delta(event_name, &value);
            if !delta.is_empty() {
                loop_text.push_str(&delta);
                if loop_text.len() > 8192 {
                    let mut cut = loop_text.len() - 8192;
                    while cut < loop_text.len() && !loop_text.is_char_boundary(cut) {
                        cut += 1;
                    }
                    loop_text.drain(..cut);
                }
                if crate::proxy::reliability::tail_is_repeating(loop_text, 128, 30) {
                    return Err(std::io::Error::other("检测到流式死循环，已切断"));
                }
            }
        }
        if let Some(collector) = collector.filter(|_| collect_usage) {
            collector.push(value).await;
            collected = true;
        }
    }
    log::trace!(
        "[{tag}] <<< SSE data: bytes={}, usage_collected={collected} (content omitted)",
        data.len()
    );
    Ok(())
}

async fn observe_terminal_block(
    tracker: &mut SuccessTerminalTracker,
    hook: &mut Option<crate::proxy::hyper_client::SuccessTerminalHook>,
    block: &str,
    eof: bool,
) {
    if hook.is_none() || tracker.failed {
        return;
    }
    let completed = match sse_event_data(block) {
        Some(data) => {
            let event_name = block
                .lines()
                .filter_map(|line| strip_sse_field(line, "event"))
                .next_back();
            tracker.observe(event_name, &data)
        }
        None => eof && terminal_json_response_succeeded(block.as_bytes()),
    };
    if completed {
        if let Some(hook) = hook.take() {
            hook().await;
        }
    }
}

/// Observe semantic completion of a compaction stream alongside usage collection.
#[derive(Default)]
struct SuccessTerminalTracker {
    failed: bool,
    chat_success: bool,
    anthropic_success: bool,
    chat_has_text: bool,
    chat_has_tools: bool,
    anthropic_has_text: bool,
    anthropic_has_tools: bool,
    responses_has_summary: bool,
    responses_has_tools: bool,
}

impl SuccessTerminalTracker {
    fn observe(&mut self, event_name: Option<&str>, data: &str) -> bool {
        if self.failed {
            return false;
        }
        if data.trim() == "[DONE]" {
            return std::mem::take(&mut self.chat_success);
        }
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            return false;
        };
        let event_name = event_name.or_else(|| value.get("type").and_then(Value::as_str));
        if matches!(
            event_name,
            Some("error" | "response.failed" | "response.incomplete")
        ) || value.get("error").is_some_and(|error| !error.is_null())
        {
            self.failed = true;
            return false;
        }
        if matches!(
            event_name,
            Some("response.completed" | "response.compaction")
        ) || value.get("object").and_then(Value::as_str) == Some("response.compaction")
        {
            let response = value.get("response").unwrap_or(&value);
            return response_completed(response, true)
                && (responses_have_summary(response)
                    || (!self.responses_has_tools
                        && self.responses_has_summary
                        && !response
                            .get("output")
                            .and_then(Value::as_array)
                            .is_some_and(|items| items.iter().any(is_response_tool_call))));
        }
        if event_name == Some("response.output_item.done") {
            if let Some(item) = value.get("item") {
                self.responses_has_tools |= is_response_tool_call(item);
                self.responses_has_summary |=
                    !crate::proxy::providers::codex_compaction::summary_from_output_items(
                        std::iter::once(item),
                    )
                    .is_empty();
            }
        }
        if event_name == Some("content_block_start") {
            self.anthropic_has_tools |=
                value.pointer("/content_block/type").and_then(Value::as_str) == Some("tool_use");
            self.anthropic_has_text |= value
                .pointer("/content_block/text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty());
        }
        if event_name == Some("content_block_delta")
            && value.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
            && value
                .pointer("/delta/text")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        {
            self.anthropic_has_text = true;
        }
        if event_name == Some("message_start") {
            self.anthropic_has_text = false;
            self.anthropic_has_tools = false;
            self.anthropic_success = false;
        }
        if event_name == Some("message_delta")
            && value.pointer("/delta/stop_reason").and_then(Value::as_str) == Some("end_turn")
        {
            self.anthropic_success = self.anthropic_has_text && !self.anthropic_has_tools;
        }
        if event_name == Some("message_stop") {
            return std::mem::take(&mut self.anthropic_success);
        }
        if let Some(choices) = value.get("choices").and_then(Value::as_array) {
            for choice in choices {
                let delta = choice.get("delta").unwrap_or(&Value::Null);
                self.chat_has_text |= chat_has_text(delta);
                if delta
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|tools| !tools.is_empty())
                {
                    self.chat_has_tools = true;
                }
            }
            if !choices.is_empty()
                && choices.iter().all(|choice| {
                    choice.get("finish_reason").and_then(Value::as_str) == Some("stop")
                })
            {
                self.chat_success = self.chat_has_text && !self.chat_has_tools;
            }
        }
        false
    }
}

pub(crate) fn terminal_json_response_succeeded(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes)
        .is_ok_and(|value| terminal_value_response_succeeded(&value))
}

pub(crate) fn terminal_value_response_succeeded(value: &Value) -> bool {
    if value.get("error").is_some_and(|error| !error.is_null())
        || value.get("type").and_then(Value::as_str) == Some("error")
    {
        return false;
    }
    if value.get("choices").is_some() {
        return chat_value_has_summary(value);
    }
    if value.get("stop_reason").is_some() {
        return value.get("stop_reason").and_then(Value::as_str) == Some("end_turn")
            && anthropic_value_has_summary(value);
    }
    let is_compact_object =
        value.get("object").and_then(Value::as_str) == Some("response.compaction");
    response_completed(value, is_compact_object) && responses_have_summary(value)
}

fn chat_has_text(message: &Value) -> bool {
    message.get("content").is_some_and(|content| match content {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(parts) => parts.iter().any(|part| {
            part.get("text")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        }),
        _ => false,
    })
}

fn chat_value_has_summary(value: &Value) -> bool {
    value
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| {
            !choices.is_empty()
                && choices.iter().all(|choice| {
                    let message = choice.get("message").unwrap_or(&Value::Null);
                    matches!(
                        choice.get("finish_reason").and_then(Value::as_str),
                        Some("stop" | "end_turn" | "stop_sequence")
                    ) && chat_has_text(message)
                        && message
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .is_none_or(|calls| calls.is_empty())
                })
        })
}

fn anthropic_value_has_summary(value: &Value) -> bool {
    value
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            !blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
                && blocks.iter().any(|block| {
                    block.get("type").and_then(Value::as_str) == Some("text")
                        && block
                            .get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|text| !text.trim().is_empty())
                })
        })
}

fn response_completed(value: &Value, allow_missing_status: bool) -> bool {
    value.get("status").map_or(allow_missing_status, |status| {
        status.as_str() == Some("completed")
    }) && value.get("error").is_none_or(Value::is_null)
}

fn is_response_tool_call(item: &Value) -> bool {
    matches!(
        item.get("type").and_then(Value::as_str),
        Some("function_call" | "custom_tool_call" | "tool_search_call")
    )
}

fn responses_have_summary(value: &Value) -> bool {
    let is_compact_object =
        value.get("object").and_then(Value::as_str) == Some("response.compaction");
    value
        .get("output")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                crate::proxy::providers::codex_compaction::is_compaction_item(item)
                    && item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
            }) || (!is_compact_object
                && !items.iter().any(is_response_tool_call)
                && !crate::proxy::providers::codex_compaction::summary_from_output_items(items)
                    .is_empty())
        })
}

/// 创建带日志记录和超时控制的透传流
pub(crate) fn create_logged_passthrough_stream_with_terminal_hook(
    stream: impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    tag: &'static str,
    usage_collector: Option<SseUsageCollector>,
    timeout_config: StreamingTimeoutConfig,
    connection_guard: Option<ActiveConnectionGuard>,
    terminal_hook: Option<crate::proxy::hyper_client::SuccessTerminalHook>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send {
    create_logged_passthrough_stream_with_model_rewrite(
        stream,
        tag,
        usage_collector,
        timeout_config,
        connection_guard,
        terminal_hook,
        None,
    )
}

/// 创建带日志记录、超时控制及可选 Claude 响应 `model` 回写的透传流
pub(crate) fn create_logged_passthrough_stream_with_model_rewrite(
    stream: impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    tag: &'static str,
    usage_collector: Option<SseUsageCollector>,
    timeout_config: StreamingTimeoutConfig,
    connection_guard: Option<ActiveConnectionGuard>,
    terminal_hook: Option<crate::proxy::hyper_client::SuccessTerminalHook>,
    force_response_model: Option<String>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send {
    create_logged_passthrough_stream_with_max_pending_bytes(
        stream,
        tag,
        usage_collector,
        timeout_config,
        connection_guard,
        terminal_hook,
        force_response_model,
        MAX_PENDING_SSE_BYTES,
    )
}

#[allow(clippy::too_many_arguments)]
fn create_logged_passthrough_stream_with_max_pending_bytes(
    stream: impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    tag: &'static str,
    usage_collector: Option<SseUsageCollector>,
    timeout_config: StreamingTimeoutConfig,
    connection_guard: Option<ActiveConnectionGuard>,
    terminal_hook: Option<crate::proxy::hyper_client::SuccessTerminalHook>,
    force_response_model: Option<String>,
    max_pending_sse_bytes: usize,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send {
    async_stream::stream! {
        let _conn_guard = connection_guard;
        let mut sse = SseBuffer::with_max_pending_bytes(max_pending_sse_bytes);
        let force_model = force_response_model
            .map(|model| model.trim().to_string())
            .filter(|model| !model.is_empty() && !model.eq_ignore_ascii_case("unknown"));
        let mut rewrite_active = force_model.is_some();
        // Keep wire rewriting separate from usage/loop inspection: after message_start
        // the remaining bytes pass through unchanged, including incomplete UTF-8.
        let mut rewrite_sse = SseBuffer::with_max_pending_bytes(max_pending_sse_bytes);
        let mut collector = usage_collector;
        let mut terminal_hook = terminal_hook;
        let mut terminal_tracker = SuccessTerminalTracker::default();
        let mut finish_guard = collector.clone().map(SseUsageFinishGuard::new);
        // Fork：loop_guard 开启时也需要解析 SSE（累计文本做死循环检测）。
        let loop_guard = timeout_config.loop_guard;
        // Keepalive also retains incomplete output events, so apply the shared
        // event budget even if diagnostics and usage collection are disabled.
        let inspect_sse_events = collector.is_some()
            || log::log_enabled!(log::Level::Debug)
            || terminal_hook.is_some()
            || loop_guard
            || timeout_config.keepalive_secs > 0;
        let mut sse_overflow_warned = false;
        let mut is_first_chunk = true;
        // Fork：死循环检测的滚动文本窗口（只保留尾部若干 KB 以限成本）。
        let mut loop_text = String::new();
        let mut pending_output = bytes::BytesMut::new();

        // 超时配置
        let first_byte_timeout = if timeout_config.first_byte_timeout > 0 {
            Some(Duration::from_secs(timeout_config.first_byte_timeout))
        } else {
            None
        };
        let idle_timeout = if timeout_config.idle_timeout > 0 {
            Some(Duration::from_secs(timeout_config.idle_timeout))
        } else {
            None
        };
        // Fork：上游静默时的 keep-alive 间隔（0=关闭）。
        let keepalive = if timeout_config.keepalive_secs > 0 {
            Some(Duration::from_secs(timeout_config.keepalive_secs))
        } else {
            None
        };

        let stream = bounded_sse_chunks(stream);
        tokio::pin!(stream);

        'outer: loop {
            // 硬超时：首字节超时或静默期超时（None = 无上限）
            let phase_timeout = if is_first_chunk {
                first_byte_timeout
            } else {
                idle_timeout
            };

            // 等待下一包时穿插 keep-alive 注释（上游静默），同时保持 phase_timeout 为硬上限。
            let mut waited = Duration::ZERO;
            let chunk_result = loop {
                let tick = match (keepalive, phase_timeout) {
                    (Some(k), Some(t)) => Some(k.min(t.saturating_sub(waited))),
                    (Some(k), None) => Some(k),
                    (None, Some(t)) => Some(t.saturating_sub(waited)),
                    (None, None) => None,
                };
                match tick {
                    Some(duration) => match tokio::time::timeout(duration, stream.next()).await {
                        Ok(got) => break got,
                        Err(_) => {
                            waited += duration;
                            if let Some(t) = phase_timeout {
                                if waited >= t {
                                    let timeout_type =
                                        if is_first_chunk { "首字节" } else { "静默期" };
                                    log::error!(
                                        "[{tag}] 流式响应{}超时 ({}秒)",
                                        timeout_type,
                                        t.as_secs()
                                    );
                                    yield Err(std::io::Error::other(format!(
                                        "流式响应{timeout_type}超时"
                                    )));
                                    break 'outer;
                                }
                            }
                            if keepalive.is_some() {
                                // Any incomplete trailing event is still private in
                                // pending_output, so this comment is emitted before it.
                                yield Ok(Bytes::from_static(
                                    crate::proxy::reliability::KEEPALIVE_COMMENT,
                                ));
                            }
                        }
                    },
                    None => break stream.next().await, // 无超时且无 keep-alive：直接等
                }
            };

            match chunk_result {
                Some(Ok(bytes)) => {
                    if is_first_chunk {
                        log::debug!(
                            "[{tag}] 已接收上游流式首包: bytes={}",
                            bytes.len()
                        );
                    }
                    is_first_chunk = false;
                    if inspect_sse_events {
                        if let Err(error) = sse.push_bytes(&bytes) {
                            yield Err(error);
                            break 'outer;
                        }
                        if sse.dropped_oversized_events() > 0 && !sse_overflow_warned {
                            sse_overflow_warned = true;
                            log::warn!(
                                "[{tag}] SSE inspection buffer exceeded {max_pending_sse_bytes} bytes; skipping oversized event(s) and resuming at next delimiter"
                            );
                        }

                        // 尝试解析并记录完整的 SSE 事件
                        while let Some(event_text) = sse.next_block() {
                            if let Err(error) = observe_sse_event(
                                collector.as_ref(), event_text, loop_guard, &mut loop_text, tag,
                            ).await {
                                yield Err(error);
                                break 'outer;
                            }
                            if terminal_hook.is_some() {
                                observe_terminal_block(&mut terminal_tracker, &mut terminal_hook, event_text, false).await;
                            }
                        }
                    }

                    let bytes = if rewrite_active {
                        if let Err(error) = rewrite_sse.try_push_bytes(&bytes) {
                            yield Err(error);
                            break 'outer;
                        }
                        while let Some(block) = rewrite_sse.next_block() {
                            let event_text = block.to_string();
                            let is_message_start = super::sse::split_sse_lines(&event_text)
                                .iter()
                                .find_map(|line| strip_sse_field(line, "event"))
                                == Some("message_start")
                                || event_text.contains("\"message_start\"");
                            let mut output = super::model_mapper::rewrite_anthropic_sse_event_block(
                                &event_text,
                                force_model.as_deref().unwrap_or(""),
                            );
                            output.push_str("\n\n");
                            yield Ok(Bytes::from(output));
                            if is_message_start {
                                rewrite_active = false;
                                break;
                            }
                        }
                        if rewrite_active {
                            continue 'outer;
                        }
                        let remainder = rewrite_sse.take_pending_bytes();
                        if remainder.is_empty() {
                            continue 'outer;
                        }
                        Bytes::from(remainder)
                    } else {
                        bytes
                    };

                    if keepalive.is_some() {
                        if let Some(complete) = buffer_complete_sse_frames(&mut pending_output, &bytes) {
                            yield Ok(complete);
                        }
                        if pending_output.len() > MAX_RESPONSE_BODY_BYTES {
                            yield Err(std::io::Error::other("SSE event exceeds response size limit"));
                            break;
                        }
                    } else {
                        yield Ok(bytes);
                    }
                }
                Some(Err(e)) => {
                    log::error!("[{tag}] 流错误: {e}");
                    yield Err(std::io::Error::other(e.to_string()));
                    break;
                }
                None => {
                    if inspect_sse_events && !sse.pending().trim().is_empty() {
                        let tail = sse.take_tail();
                        if let Err(error) = observe_sse_event(
                            collector.as_ref(), &tail, loop_guard, &mut loop_text, tag,
                        ).await {
                            yield Err(error);
                            break 'outer;
                        }
                        observe_terminal_block(&mut terminal_tracker, &mut terminal_hook, &tail, true).await;
                    }
                    // Match the shared parser's EOF handling for a message_start
                    // without a final blank line, preserving its original line ending.
                    if rewrite_active {
                        let tail = rewrite_sse.take_tail();
                        if !tail.is_empty() {
                            let body = tail.trim_end_matches(['\r', '\n']);
                            let trailing = &tail[body.len()..];
                            let mut output = super::model_mapper::rewrite_anthropic_sse_event_block(
                                body,
                                force_model.as_deref().unwrap_or(""),
                            );
                            output.push_str(trailing);
                            yield Ok(Bytes::from(output));
                        }
                    }
                    // Preserve an upstream tail without a final delimiter at EOF.
                    if !pending_output.is_empty() {
                        yield Ok(pending_output.split().freeze());
                    }
                    // Chat gateways can close cleanly after finish_reason without [DONE].
                    if terminal_tracker.chat_success && !terminal_tracker.failed {
                        if let Some(hook) = terminal_hook.take() {
                            hook().await;
                        }
                    }
                    // 流正常结束
                    break;
                }
            }
        }

        if let Some(c) = collector.take() {
            c.finish().await;
        }
        if let Some(guard) = &mut finish_guard {
            guard.disarm();
        }
    }
}

fn is_safe_diagnostic_header(name: &str) -> bool {
    matches!(
        name,
        "content-type"
            | "content-encoding"
            | "content-length"
            | "retry-after"
            | "cf-ray"
            | "x-request-id"
            | "request-id"
            | "x-correlation-id"
    ) || name.starts_with("x-ratelimit-")
        || name.starts_with("ratelimit-")
}

fn bounded_header_value(value: &axum::http::HeaderValue) -> Option<String> {
    let value = value.to_str().ok()?;
    let mut bounded = value.chars().take(160).collect::<String>();
    if value.chars().count() > 160 {
        bounded.push('…');
    }
    Some(bounded)
}

fn format_headers(headers: &HeaderMap) -> String {
    let mut entries = headers
        .keys()
        .map(|key| {
            let name = key.as_str();
            if !is_safe_diagnostic_header(name) {
                return name.to_string();
            }

            let values = headers
                .get_all(key)
                .iter()
                .filter_map(bounded_header_value)
                .collect::<Vec<_>>();
            if values.is_empty() {
                name.to_string()
            } else {
                format!("{name}={}", values.join("|"))
            }
        })
        .collect::<Vec<_>>();
    entries.sort();
    format!("[{}]", entries.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_config::AppType;
    use crate::database::Database;
    use crate::error::AppError;
    use crate::provider::ProviderMeta;
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use std::sync::Arc;

    #[tokio::test]
    async fn magpie_search_passthrough_filter_drops_only_cards_and_removes_mixed_fields() {
        let input = concat!(
            "data: {\"id\":\"c1\",\"choices\":[],\"magpie_search\":{\"query\":\"q\",\"hits\":[]}}\r\n\r\n",
            "event: chunk\r\ndata: {\"id\":\"c1\",\"choices\":[{\"delta\":{\"content\":\"answer\"}}],\"magpie_search\":{\"query\":\"q\",\"hits\":[]}}\r\n\r\n",
            "data: [DONE]\n\n"
        );
        let stream = futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(input))]);
        let output: Vec<Bytes> = strip_magpie_search_sse(stream, true)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        let output = String::from_utf8(output.concat()).unwrap();
        assert!(!output.contains("\"magpie_search\""));
        assert!(!output.contains("\"choices\":[]"));
        assert!(output.contains("\"content\":\"answer\""));
        assert!(output.contains("data: [DONE]\n\n"));

        let no_cards = "event: message\r\ndata: {\"text\":\"unchanged\"}\r\n\r\n";
        let stream = futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(no_cards))]);
        let output: Vec<Bytes> = strip_magpie_search_sse(stream, true)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(String::from_utf8(output.concat()).unwrap(), no_cards);
    }

    #[test]
    fn magpie_search_whole_chat_response_removes_only_the_private_extension() {
        let original = Bytes::from_static(
            br#"{"id":"c1","choices":[{"message":{"content":"ok"}}],"magpie_search":{"query":"q","hits":[]}}"#,
        );
        let (cleaned, changed) = strip_magpie_search_json_body(original);
        assert!(changed);
        let value: Value = serde_json::from_slice(&cleaned).unwrap();
        assert!(value.get("magpie_search").is_none());
        assert_eq!(value["choices"][0]["message"]["content"], "ok");
    }

    #[test]
    fn magpie_stream_reply_uses_response_completed_object() {
        let mut reply = MagpieStreamReply::default();
        reply.observe(
            b"event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}",
        );
        reply.observe(
            b"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"output\":[{\"text\":\"hi\"}]}}",
        );
        assert_eq!(
            reply.into_value(),
            serde_json::json!({"id":"r1","output":[{"text":"hi"}]})
        );
    }

    #[test]
    fn magpie_stream_reply_bounds_generic_event_collection() {
        let mut reply = MagpieStreamReply::default();
        for index in 0..=MAX_MAGPIE_STREAM_REPLY_EVENTS {
            let event = serde_json::json!({"type":"message.delta","index":index});
            let frame = format!("data: {event}");
            reply.observe(frame.as_bytes());
        }
        let reply = reply.into_value();
        assert_eq!(reply["type"], "magpie.stream");
        assert_eq!(
            reply["events"].as_array().unwrap().len(),
            MAX_MAGPIE_STREAM_REPLY_EVENTS
        );
        assert_eq!(reply["truncated"], true);
    }

    #[test]
    fn magpie_middleware_response_results_rewrite_in_order_and_ignore_gateway_hooks() {
        let mut body = serde_json::json!({"text":"original"});
        let changed = apply_magpie_middleware_response_results(
            &mut body,
            &[
                serde_json::json!({
                    "kind":"gateway",
                    "defined":true,
                    "value":{"text":"gateway-observation"}
                }),
                serde_json::json!({
                    "kind":"middleware",
                    "defined":true,
                    "value":{"text":"first"}
                }),
                serde_json::json!({
                    "kind":"middleware",
                    "defined":true,
                    "value":{"text":"second"}
                }),
            ],
        );

        assert!(changed);
        assert_eq!(body["text"], "second");
    }

    #[tokio::test]
    async fn gateway_usage_collection_stays_enabled_when_diagnostics_are_disabled() {
        let state = crate::proxy::server::ProxyState::for_test(Arc::new(
            crate::database::Database::memory().unwrap(),
        ));
        state.config.write().await.enable_logging = false;

        assert!(super::usage_collection_enabled(&state, Some("gateway-key")));
        assert!(!super::usage_collection_enabled(&state, None));
    }

    fn reliability_timeouts(keepalive_secs: u64, loop_guard: bool) -> StreamingTimeoutConfig {
        StreamingTimeoutConfig {
            first_byte_timeout: 0,
            idle_timeout: 0,
            keepalive_secs,
            loop_guard,
        }
    }

    #[tokio::test]
    async fn native_multiline_sse_preserves_bytes_and_records_usage_for_every_protocol() {
        use crate::proxy::handler_config::{
            CLAUDE_PARSER_CONFIG, CODEX_PARSER_CONFIG, GEMINI_PARSER_CONFIG, OPENAI_PARSER_CONFIG,
        };

        for (parser, source, expected_input, expected_output) in [
            (
                CLAUDE_PARSER_CONFIG,
                concat!(
                    "event: message_start\r\ndata: {\"type\":\"message_start\",\r\n",
                    "data: \"message\":{\"id\":\"msg_multiline\",\"model\":\"claude\",\"usage\":{\"input_tokens\":100,\"output_tokens\":0}}}\r\n\r\n",
                    "event: message_delta\r\ndata: {\"type\":\"message_delta\",\r\n",
                    "data: \"usage\":{\"output_tokens\":25}}\r\n\r\n"
                ),
                100,
                25,
            ),
            (
                CODEX_PARSER_CONFIG,
                concat!(
                    "event: response.completed\ndata: {\"type\":\"response.completed\",\n",
                    "data: \"response\":{\"id\":\"resp_multiline\",\"model\":\"gpt-test\",\"usage\":{\"input_tokens\":101,\"output_tokens\":26}}}\n\n"
                ),
                101,
                26,
            ),
            (
                OPENAI_PARSER_CONFIG,
                concat!(
                    "data: {\"id\":\"chat_multiline\",\"model\":\"chat-test\",\n",
                    "data: \"usage\":{\"prompt_tokens\":102,\"completion_tokens\":27},\"choices\":[]}\n\n"
                ),
                102,
                27,
            ),
            (
                GEMINI_PARSER_CONFIG,
                concat!(
                    "data: {\"responseId\":\"gemini_multiline\",\"modelVersion\":\"gemini-test\",\n",
                    "data: \"usageMetadata\":{\"promptTokenCount\":103,\"candidatesTokenCount\":28,\"totalTokenCount\":131}}\n\n"
                ),
                103,
                28,
            ),
        ] {
            // Exercise a split inside the data field itself, not just event
            // boundaries, on the real passthrough/collector path.
            for split in [0, source.len() / 2, source.len()] {
                let captured = Arc::new(std::sync::Mutex::new(None));
                let collector = SseUsageCollector::new(
                    std::time::Instant::now(),
                    parser.stream_event_filter,
                    {
                        let captured = captured.clone();
                        move |events, _| {
                            *captured.lock().unwrap() = (parser.stream_parser)(&events);
                        }
                    },
                );
                let upstream = futures::stream::iter(vec![
                    Ok::<_, std::io::Error>(Bytes::copy_from_slice(&source.as_bytes()[..split])),
                    Ok(Bytes::copy_from_slice(&source.as_bytes()[split..])),
                ]);
                let results: Vec<_> = create_logged_passthrough_stream_with_terminal_hook(
                    upstream,
                    "multiline-test",
                    Some(collector),
                    reliability_timeouts(0, false),
                    None,
                    None,
                )
                .collect()
                .await;
                let bytes: Vec<_> = results
                    .into_iter()
                    .flat_map(|chunk| chunk.expect("passthrough").to_vec())
                    .collect();
                assert_eq!(bytes, source.as_bytes());
                let usage = captured.lock().unwrap().clone().expect("parsed multiline usage");
                assert_eq!(usage.input_tokens, expected_input, "{}", parser.app_type_str);
                assert_eq!(usage.output_tokens, expected_output, "{}", parser.app_type_str);
            }
        }
    }

    #[tokio::test]
    async fn native_multiline_usage_at_eof_is_recorded_once() {
        use crate::proxy::handler_config::OPENAI_PARSER_CONFIG;

        let source = concat!(
            "data: {\"id\":\"chat_eof\",\"model\":\"chat-test\",\n",
            "data: \"usage\":{\"prompt_tokens\":12,\"completion_tokens\":7},\"choices\":[]}"
        );
        let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collector = SseUsageCollector::new(
            std::time::Instant::now(),
            OPENAI_PARSER_CONFIG.stream_event_filter,
            {
                let captured = captured.clone();
                move |events, _| *captured.lock().unwrap() = events
            },
        );
        let output: Vec<_> = create_logged_passthrough_stream_with_terminal_hook(
            futures::stream::once(async move { Ok(Bytes::from_static(source.as_bytes())) }),
            "multiline-eof-test",
            Some(collector),
            reliability_timeouts(0, false),
            None,
            None,
        )
        .collect()
        .await;
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].as_ref().unwrap().as_ref(), source.as_bytes());
        let events = captured.lock().unwrap();
        assert_eq!(events.len(), 1);
        let usage = (OPENAI_PARSER_CONFIG.stream_parser)(&events).expect("EOF usage");
        assert_eq!((usage.input_tokens, usage.output_tokens), (12, 7));
    }

    #[test]
    fn keepalive_framing_preserves_every_transport_split() {
        for delimiter in ["\n\n", "\r\n\r\n", "\r\n\n", "\n\r\n"] {
            let source =
                format!("data: {{\"text\":\"你好\"}}{delimiter}data: {{\"n\":2}}{delimiter}");
            for split in 0..=source.len() {
                let mut pending = bytes::BytesMut::new();
                let mut output = Vec::new();
                for chunk in [&source.as_bytes()[..split], &source.as_bytes()[split..]] {
                    if let Some(complete) = buffer_complete_sse_frames(&mut pending, chunk) {
                        output.extend_from_slice(&complete);
                    }
                }
                assert!(pending.is_empty(), "split={split}, delimiter={delimiter:?}");
                assert_eq!(output, source.as_bytes());
            }
        }
    }

    #[tokio::test]
    async fn keepalive_before_partial_utf8_event_does_not_corrupt_data() {
        let original = "data: {\"delta\":{\"text\":\"你好\"}}\r\n\r\n";
        let split = original.find('你').unwrap() + 1;
        let upstream = async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::copy_from_slice(&original.as_bytes()[..split]));
            tokio::time::sleep(Duration::from_millis(1100)).await;
            yield Ok(Bytes::copy_from_slice(&original.as_bytes()[split..]));
        };
        let mut stream = Box::pin(create_logged_passthrough_stream_with_terminal_hook(
            upstream,
            "test",
            None,
            reliability_timeouts(1, false),
            None,
            None,
        ));
        let heartbeat = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            heartbeat.as_ref(),
            crate::proxy::reliability::KEEPALIVE_COMMENT
        );
        let event = stream.next().await.unwrap().unwrap();
        assert_eq!(event.as_ref(), original.as_bytes());
        let event = std::str::from_utf8(&event).unwrap();
        let data = strip_sse_field(event.lines().next().unwrap(), "data").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(data).unwrap()["delta"]["text"],
            "你好"
        );
    }

    #[tokio::test]
    async fn model_rewrite_keeps_heartbeats_outside_partial_utf8_events() {
        let original = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"upstream\",\"text\":\"你好\"}}\r\n\r\n";
        let split = original.find('你').unwrap() + 1;
        let upstream = async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::copy_from_slice(&original.as_bytes()[..split]));
            tokio::time::sleep(Duration::from_millis(1100)).await;
            yield Ok(Bytes::copy_from_slice(&original.as_bytes()[split..]));
        };
        let mut stream = Box::pin(create_logged_passthrough_stream_with_model_rewrite(
            upstream,
            "test",
            None,
            reliability_timeouts(1, true),
            None,
            None,
            Some("client-model".to_string()),
        ));
        let heartbeat = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            heartbeat.as_ref(),
            crate::proxy::reliability::KEEPALIVE_COMMENT
        );
        let event = stream.next().await.unwrap().unwrap();
        let text = std::str::from_utf8(&event).unwrap();
        let data = super::super::sse::split_sse_lines(text)
            .into_iter()
            .find_map(|line| strip_sse_field(line, "data"))
            .unwrap();
        let message: Value = serde_json::from_str(data).unwrap();
        assert_eq!(message["message"]["model"], "client-model");
        assert_eq!(message["message"]["text"], "你好");
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn model_rewrite_preserves_loop_guard_after_message_start() {
        let head = Bytes::from_static(
            b"event: message_start\ndata: {\"message\":{\"model\":\"upstream\"}}\n\n",
        );
        let delta =
            Bytes::from_static(b"data: {\"delta\":{\"type\":\"text_delta\",\"text\":\"ha \"}}\n\n");
        let upstream = futures::stream::iter(
            std::iter::once(Ok::<_, std::io::Error>(head))
                .chain((0..40).map(move |_| Ok(delta.clone()))),
        );
        let output: Vec<_> = create_logged_passthrough_stream_with_model_rewrite(
            upstream,
            "test",
            None,
            reliability_timeouts(0, true),
            None,
            None,
            Some("client-model".to_string()),
        )
        .collect()
        .await;
        assert!(std::str::from_utf8(output[0].as_ref().unwrap())
            .unwrap()
            .contains("\"model\":\"client-model\""));
        assert!(output.iter().any(Result::is_err));
        assert!(output.len() < 41);
    }

    #[tokio::test]
    async fn disabled_keepalive_keeps_transport_chunks_unchanged() {
        let chunks = vec![
            Bytes::from_static(b"data: {\"delta\":"),
            Bytes::from_static(b"\"text\"}\n\n"),
        ];
        let upstream = futures::stream::iter(chunks.clone().into_iter().map(Ok));
        let output: Vec<_> = create_logged_passthrough_stream_with_terminal_hook(
            upstream,
            "test",
            None,
            reliability_timeouts(0, false),
            None,
            None,
        )
        .collect()
        .await;
        assert_eq!(
            output.into_iter().map(Result::unwrap).collect::<Vec<_>>(),
            chunks
        );
    }

    #[tokio::test]
    async fn keepalive_http_response_delivers_events_past_original_content_length() {
        use http_body_util::BodyExt;
        let (client, server) = tokio::io::duplex(4096);
        let server_task = tokio::spawn(async move {
            hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    hyper_util::rt::TokioIo::new(server),
                    hyper::service::service_fn(|_| async {
                        let upstream = async_stream::stream! {
                            yield Ok(Bytes::from_static(b"data: {}\n\n"));
                            tokio::time::sleep(Duration::from_millis(1100)).await;
                            yield Ok(Bytes::from_static(b"data: {}\n\n"));
                        };
                        let mut headers = HeaderMap::new();
                        headers.insert("content-type", "text/event-stream".parse().unwrap());
                        headers.insert("content-length", "20".parse().unwrap());
                        let mut config = reliability_timeouts(1, false);
                        let headers = prepare_streaming_headers(&headers, &mut config);
                        let stream = create_logged_passthrough_stream_with_terminal_hook(
                            upstream, "test", None, config, None, None,
                        );
                        let mut response = Response::new(axum::body::Body::from_stream(stream));
                        *response.headers_mut() = headers;
                        Ok::<_, std::convert::Infallible>(response)
                    }),
                )
                .await
                .unwrap();
        });
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(client))
                .await
                .unwrap();
        let client_task = tokio::spawn(connection);
        let response = sender
            .send_request(
                http::Request::builder()
                    .uri("http://localhost/")
                    .body(http_body_util::Empty::<Bytes>::new())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(!response.headers().contains_key("content-length"));
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(text.matches("data: {}\n\n").count(), 2, "{text:?}");
        assert!(text.contains(": keep-alive\n\n"), "{text:?}");
        drop(sender);
        client_task.await.unwrap().unwrap();
        server_task.await.unwrap();
    }

    #[test]
    fn compressed_passthrough_disables_byte_rewriting_and_keeps_entity_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "gzip".parse().unwrap());
        headers.insert("content-length", "20".parse().unwrap());
        let mut config = reliability_timeouts(1, true);
        let prepared = prepare_streaming_headers(&headers, &mut config);
        assert_eq!(prepared["content-encoding"], "gzip");
        assert_eq!(prepared["content-length"], "20");
        assert_eq!(config.keepalive_secs, 0);
        assert!(!config.loop_guard);
    }

    async fn loop_guard_result(event: Value) -> (usize, bool) {
        let bytes = Bytes::from(format!("data: {event}\n\n"));
        let upstream = futures::stream::iter((0..40).map(move |_| Ok(bytes.clone())));
        let results: Vec<_> = create_logged_passthrough_stream_with_terminal_hook(
            upstream,
            "test",
            None,
            reliability_timeouts(0, true),
            None,
            None,
        )
        .collect()
        .await;
        (
            results.iter().filter(|item| item.is_ok()).count(),
            results.iter().any(|item| item.is_err()),
        )
    }

    #[tokio::test]
    async fn loop_guard_preserves_tool_arguments_but_stops_text_loops_across_protocols() {
        let (events, failed) = loop_guard_result(
            serde_json::json!({"type":"response.function_call_arguments.delta", "delta":"0,"}),
        )
        .await;
        assert_eq!(events, 40);
        assert!(!failed, "valid repeated tool arguments must not be cut off");
        for event in [
            serde_json::json!({"type":"response.output_text.delta", "delta":"ha "}),
            serde_json::json!({"delta":{"type":"text_delta","text":"ha "}}),
            serde_json::json!({"choices":[{"delta":{"content":"ha "}}]}),
            serde_json::json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"tool"}},{"text":"ha "}]}}]}),
        ] {
            let (events, failed) = loop_guard_result(event.clone()).await;
            assert!(failed && events < 40, "text loop was not stopped: {event}");
        }
    }

    #[tokio::test]
    async fn billing_multiplier_request_snapshot_survives_provider_change_and_delete(
    ) -> Result<(), AppError> {
        let db = Arc::new(Database::memory()?);
        seed_pricing(&db)?;
        insert_provider(
            &db,
            "snapshot",
            "claude",
            ProviderMeta {
                billing_multiplier: Some("0.5".into()),
                ..Default::default()
            },
        )?;
        let selected = db
            .get_provider_by_id("snapshot", &crate::app_config::AppType::Claude)?
            .unwrap();
        let rates = crate::provider::billing_rates(&selected);
        let state = build_state(db.clone());
        for (index, mutation) in [
            "UPDATE providers SET meta='{}' WHERE id='snapshot'",
            "DELETE FROM providers WHERE id='snapshot'",
        ]
        .iter()
        .enumerate()
        {
            {
                let conn = crate::database::lock_conn!(db.conn);
                conn.execute(mutation, [])?;
            }
            log_usage_internal(
                &state,
                "snapshot",
                rates,
                false,
                "claude",
                "resp-model",
                "resp-model",
                "resp-model",
                None,
                TokenUsage {
                    input_tokens: 1000000,
                    message_id: Some(format!("snapshot-{index}")),
                    ..Default::default()
                },
                1,
                None,
                index == 1,
                200,
                None,
                None,
                None,
                None,
            )
            .await;
        }
        let conn = crate::database::lock_conn!(db.conn);
        let rows: i64 = conn.query_row("SELECT COUNT(*) FROM proxy_request_logs WHERE provider_id='snapshot' AND cost_multiplier='0.5' AND CAST(total_cost_usd AS REAL)=0.5", [], |r| r.get(0))?;
        assert_eq!(rows, 2);
        Ok(())
    }

    #[test]
    fn sse_data_starts_output_skips_metadata_events() {
        // Common empty / keepalive / non-JSON payloads
        assert!(!sse_data_starts_output(Some("ping"), r#"{"type":"ping"}"#));
        assert!(!sse_data_starts_output(
            Some("keepalive"),
            r#"{"type":"keepalive"}"#
        ));
        assert!(!sse_data_starts_output(None, "[DONE]"));
        assert!(!sse_data_starts_output(None, "  "));
        assert!(!sse_data_starts_output(None, "not-json"));

        // Anthropic Messages API: skip lifecycle/empty shells, trigger on real content/thinking/tool starts
        assert!(!sse_data_starts_output(
            Some("message_start"),
            r#"{"type":"message_start","message":{"id":"msg_1","content":[]}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":""}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("message_delta"),
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":10}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("message_stop"),
            r#"{"type":"message_stop"}"#
        ));
        assert!(sse_data_starts_output(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}"#
        ));
        assert!(sse_data_starts_output(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}"#
        ));
        assert!(sse_data_starts_output(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"a\":"}}"#
        ));
        assert!(sse_data_starts_output(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"ls"}}"#
        ));
        assert!(sse_data_starts_output(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#
        ));
        assert!(sse_data_starts_output(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":"abc"}}"#
        ));

        // OpenAI Responses API: skip created/in_progress/message shell/content_part.added/completed
        assert!(!sse_data_starts_output(
            Some("response.created"),
            r#"{"type":"response.created"}"#
        ));
        assert!(!sse_data_starts_output(
            None,
            r#"{"type":"response.in_progress","response":{}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("response.output_item.added"),
            r#"{"type":"response.output_item.added","item":{"type":"message","role":"assistant","content":[]}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("response.content_part.added"),
            r#"{"type":"response.content_part.added","part":{"type":"output_text","text":""}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("response.output_text.delta"),
            r#"{"type":"response.output_text.delta","delta":""}"#
        ));
        assert!(!sse_data_starts_output(
            Some("response.completed"),
            r#"{"type":"response.completed","response":{"usage":{"output_tokens":5}}}"#
        ));
        assert!(!sse_data_starts_output(
            Some("response.failed"),
            r#"{"type":"response.failed","response":{"error":{"message":"boom"}}}"#
        ));
        assert!(sse_data_starts_output(
            Some("response.output_text.delta"),
            r#"{"type":"response.output_text.delta","delta":"hi"}"#
        ));
        assert!(sse_data_starts_output(
            Some("response.reasoning_text.delta"),
            r#"{"type":"response.reasoning_text.delta","delta":"step"}"#
        ));
        assert!(sse_data_starts_output(
            Some("response.reasoning.delta"),
            r#"{"type":"response.reasoning.delta","delta":"step"}"#
        ));
        assert!(sse_data_starts_output(
            Some("response.function_call_arguments.delta"),
            r#"{"type":"response.function_call_arguments.delta","delta":"{"}"#
        ));
        assert!(sse_data_starts_output(
            Some("response.output_item.added"),
            r#"{"type":"response.output_item.added","item":{"type":"reasoning","id":"rs_1"}}"#
        ));
        assert!(sse_data_starts_output(
            Some("response.output_item.added"),
            r#"{"type":"response.output_item.added","item":{"type":"function_call","id":"fc_1"}}"#
        ));

        // OpenAI Chat Completions API: skip empty choices / usage-only / empty delta chunks,
        // while keeping `delta.role` so hidden-reasoning models don't drop reasoning time (#9858).
        assert!(!sse_data_starts_output(
            None,
            r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":20}}"#
        ));
        assert!(!sse_data_starts_output(
            None,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#
        ));
        assert!(sse_data_starts_output(
            None,
            r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}"#
        ));
        assert!(sse_data_starts_output(
            None,
            r#"{"choices":[{"delta":{"content":"hi"}}]}"#
        ));
        assert!(sse_data_starts_output(
            None,
            r#"{"choices":[{"delta":{"reasoning_content":"think"}}]}"#
        ));
        assert!(sse_data_starts_output(
            None,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1"}]}}]}"#
        ));

        // Gemini API: skip empty candidates/parts/usage-only chunks, trigger on text or functionCall
        assert!(!sse_data_starts_output(
            None,
            r#"{"candidates":[{"content":{"parts":[]}}]}"#
        ));
        assert!(!sse_data_starts_output(
            None,
            r#"{"candidates":[{"content":{"parts":[{"text":""}]}}]}"#
        ));
        assert!(!sse_data_starts_output(
            None,
            r#"{"usageMetadata":{"promptTokenCount":10,"totalTokenCount":20}}"#
        ));
        assert!(sse_data_starts_output(
            None,
            r#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}]}"#
        ));
        assert!(sse_data_starts_output(
            None,
            r#"{"candidates":[{"content":{"parts":[{"thought":true,"text":"hmm"}]}}]}"#
        ));
        assert!(sse_data_starts_output(
            None,
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"ls","args":{}}}]}}]}"#
        ));
    }

    /// 回归：Anthropic 流式响应在 `message_start` 后可能先经历模型思考/排队延迟才发出首个内容块，
    /// `first_token_ms` 必须落在首个真实内容事件上，不能提前记在 `message_start`。
    #[tokio::test]
    async fn first_token_ms_skips_anthropic_message_start_and_empty_text_block() {
        let start = std::time::Instant::now();
        let recorded = Arc::new(std::sync::Mutex::new(None));
        let recorded_in_cb = recorded.clone();
        let collector = SseUsageCollector::new(
            start,
            Some(super::super::handler_config::claude_stream_usage_event_filter),
            move |_events, first_token_ms| {
                *recorded_in_cb.lock().unwrap() =
                    Some((first_token_ms, start.elapsed().as_millis() as u64));
            },
        );

        let upstream = async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::from(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"content\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
            ));
            yield Ok(Bytes::from(
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            ));
            tokio::time::sleep(Duration::from_millis(60)).await;
            yield Ok(Bytes::from(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
            ));
            tokio::time::sleep(Duration::from_millis(60)).await;
            yield Ok(Bytes::from(
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":120}}\n\n",
            ));
        };
        let stream = create_logged_passthrough_stream_with_terminal_hook(
            upstream,
            "test",
            Some(collector),
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
        );
        futures::pin_mut!(stream);
        while stream.next().await.is_some() {}

        let (first_token_ms, latency_ms) = recorded.lock().unwrap().expect("collector finished");
        let first_token_ms = first_token_ms.expect("first output recorded");
        assert!(
            first_token_ms >= 50,
            "expected first_token_ms after message_start delay, got {first_token_ms}"
        );
        assert!(
            latency_ms >= first_token_ms + 50,
            "first_token_ms={first_token_ms}, latency_ms={latency_ms}"
        );
    }

    /// 隐藏推理的耗时：上游先发一个不带内容的开头，过 80ms 才开始吐正文。
    const HIDDEN_REASONING_MS: u64 = 80;

    /// 把（已经转换过的）流交给收集器跑完，返回记下的 first_token_ms。
    async fn first_token_through<T>(
        stream: impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
        converted_stream: bool,
        convert: impl FnOnce(
            std::pin::Pin<Box<dyn futures::Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
        ) -> T,
    ) -> u64
    where
        T: futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    {
        let start = std::time::Instant::now();
        let recorded = Arc::new(std::sync::Mutex::new(None));
        let recorded_in_cb = recorded.clone();
        let callback = move |_events, first_token_ms| {
            *recorded_in_cb.lock().unwrap() = Some(first_token_ms);
        };
        let collector = if converted_stream {
            SseUsageCollector::new_for_converted_stream(start, None, callback)
        } else {
            SseUsageCollector::new(start, None, callback)
        };
        let stream = if converted_stream {
            Box::pin(observe_upstream_timing(stream, Some(collector.clone())))
                as std::pin::Pin<
                    Box<dyn futures::Stream<Item = Result<Bytes, std::io::Error>> + Send>,
                >
        } else {
            Box::pin(stream)
        };
        let stream = convert(stream);
        let stream = create_logged_passthrough_stream_with_terminal_hook(
            stream,
            "test",
            Some(collector),
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
        );
        futures::pin_mut!(stream);
        while stream.next().await.is_some() {}
        let recorded = *recorded.lock().unwrap();
        recorded
            .expect("collector finished")
            .expect("first output recorded")
    }

    fn chat_hidden_reasoning_upstream(
    ) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
        async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::from(
                "data: {\"id\":\"c1\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n",
            ));
            tokio::time::sleep(Duration::from_millis(HIDDEN_REASONING_MS)).await;
            yield Ok(Bytes::from(
                "data: {\"id\":\"c1\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"}}]}\n\n",
            ));
            yield Ok(Bytes::from(
                "data: {\"id\":\"c1\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":300,\"completion_tokens_details\":{\"reasoning_tokens\":250}}}\n\n",
            ));
            yield Ok(Bytes::from("data: [DONE]\n\n"));
        }
    }

    /// 回归：Claude Code 接 OpenAI Chat 上游、隐藏推理时，转换层要等正文才合成内容帧。
    /// 按内容帧算首字会把推理时间扣出生成窗口（分子却含推理 token），转换流必须
    /// 从第一个非元数据事件算。
    #[tokio::test]
    async fn converted_chat_to_anthropic_keeps_hidden_reasoning_in_generation_window() {
        let converted = first_token_through(
            chat_hidden_reasoning_upstream(),
            true,
            super::super::providers::streaming::create_anthropic_sse_stream,
        )
        .await;
        assert!(
            converted < HIDDEN_REASONING_MS,
            "converted stream first_token_ms={converted}"
        );
        // 对照：同一条流按内容帧判，首字被推到正文开始
        let semantic = first_token_through(
            chat_hidden_reasoning_upstream(),
            false,
            super::super::providers::streaming::create_anthropic_sse_stream,
        )
        .await;
        assert!(
            semantic >= HIDDEN_REASONING_MS,
            "semantic first_token_ms={semantic}"
        );
    }

    /// 回归：Claude Code 接 OpenAI Responses 上游、推理条目不带 summary 时，转换层
    /// 只在推理结束后才开 thinking 块；首字同样要从第一个非元数据事件算。
    #[tokio::test]
    async fn converted_responses_to_anthropic_keeps_hidden_reasoning_in_generation_window() {
        let upstream = async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::from(
                "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"m\",\"status\":\"in_progress\",\"output\":[]}}\n\n",
            ));
            yield Ok(Bytes::from(
                "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
            ));
            tokio::time::sleep(Duration::from_millis(HIDDEN_REASONING_MS)).await;
            yield Ok(Bytes::from(
                "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
            ));
            yield Ok(Bytes::from(
                "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[]}}\n\n",
            ));
            yield Ok(Bytes::from(
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"output_index\":1,\"content_index\":0,\"delta\":\"hello\"}\n\n",
            ));
            yield Ok(Bytes::from(
                "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"m\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":300,\"output_tokens_details\":{\"reasoning_tokens\":250}}}}\n\n",
            ));
        };
        let converted = first_token_through(
            upstream,
            true,
            |upstream| super::super::providers::streaming_responses::create_anthropic_sse_stream_from_responses_with_web_search_options(upstream, None, None),
        )
        .await;
        assert!(
            converted < HIDDEN_REASONING_MS,
            "converted stream first_token_ms={converted}"
        );
    }

    /// 回归：上游 response.created 不带 usage 时，首个被 usage 过滤器收下的是
    /// 结尾的 completed；首 token 时间必须仍落在首个输出事件上。
    #[tokio::test]
    async fn first_token_ms_tracks_first_output_not_first_usage_event() {
        let start = std::time::Instant::now();
        let recorded = Arc::new(std::sync::Mutex::new(None));
        let recorded_in_cb = recorded.clone();
        let collector = SseUsageCollector::new(
            start,
            Some(super::super::handler_config::codex_stream_usage_event_filter),
            move |events, first_token_ms| {
                *recorded_in_cb.lock().unwrap() = Some((
                    events.len(),
                    first_token_ms,
                    start.elapsed().as_millis() as u64,
                ));
            },
        );

        let upstream = async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::from(
                "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{}}\n\n",
            ));
            tokio::time::sleep(Duration::from_millis(60)).await;
            yield Ok(Bytes::from(
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
            ));
            tokio::time::sleep(Duration::from_millis(60)).await;
            yield Ok(Bytes::from(
                "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}}\n\n",
            ));
        };
        let stream = create_logged_passthrough_stream_with_terminal_hook(
            upstream,
            "test",
            Some(collector),
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
        );
        futures::pin_mut!(stream);
        while stream.next().await.is_some() {}

        let (collected, first_token_ms, latency_ms) =
            recorded.lock().unwrap().expect("collector finished");
        assert_eq!(collected, 1, "only the completed event carries usage");
        let first_token_ms = first_token_ms.expect("first output recorded");
        assert!(first_token_ms >= 50, "first_token_ms={first_token_ms}");
        assert!(
            latency_ms >= first_token_ms + 50,
            "first_token_ms={first_token_ms}, latency_ms={latency_ms}"
        );
    }

    #[test]
    fn format_headers_keeps_only_allowlisted_diagnostic_values() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer super-secret".parse().unwrap());
        headers.insert("set-cookie", "session=cookie-secret".parse().unwrap());
        headers.insert("retry-after", "30".parse().unwrap());
        headers.insert("x-ratelimit-remaining", "2".parse().unwrap());
        headers.insert("cf-ray", "abc123-SJC".parse().unwrap());

        let formatted = format_headers(&headers);
        assert!(formatted.contains("authorization"), "{formatted}");
        assert!(formatted.contains("set-cookie"), "{formatted}");
        assert!(formatted.contains("retry-after=30"), "{formatted}");
        assert!(formatted.contains("x-ratelimit-remaining=2"), "{formatted}");
        assert!(formatted.contains("cf-ray=abc123-SJC"), "{formatted}");
        assert!(!formatted.contains("super-secret"), "{formatted}");
        assert!(!formatted.contains("cookie-secret"), "{formatted}");
    }

    #[tokio::test]
    async fn read_decoded_body_rejects_compressed_bomb_without_full_expansion() {
        // 128 MiB+1 全零 payload 的 gzip 只有 ~130 KiB：原始读取上限拦不住它，
        // 只有解压侧的有界解码能拒绝。若解码退化为"先完整展开再比较"，
        // 展开后长度 > MAX_RESPONSE_BODY_BYTES 的 payload 会成功返回（测试失败）。
        let payload = vec![0u8; MAX_RESPONSE_BODY_BYTES + 1];
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, &payload).unwrap();
        let compressed = encoder.finish().unwrap();
        assert!(compressed.len() < MAX_RESPONSE_BODY_BYTES);

        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "gzip".parse().unwrap());
        let response =
            ProxyResponse::buffered(http::StatusCode::OK, headers, Bytes::from(compressed));

        let result = read_decoded_body(response, "test", Duration::ZERO).await;
        assert!(
            matches!(result, Err(ProxyError::ResponseBodyTooLarge(_))),
            "压缩炸弹应被拒绝而不是完整展开: {:?}",
            result.map(|(_, _, body)| body.len())
        );
    }

    fn response_with_content_type(
        status: http::StatusCode,
        content_type: Option<&'static str>,
    ) -> ProxyResponse {
        let mut headers = HeaderMap::new();
        if let Some(content_type) = content_type {
            headers.insert("content-type", content_type.parse().unwrap());
        }
        ProxyResponse::buffered(status, headers, Bytes::new())
    }

    #[test]
    fn stream_request_without_content_type_is_treated_as_sse() {
        // chatgpt.com 的 Codex Responses 回包不带 Content-Type。
        let response = response_with_content_type(http::StatusCode::OK, None);
        assert!(is_sse_response(&response, true));
        assert!(!is_sse_response(&response, false));
    }

    #[test]
    fn declared_content_type_wins_over_stream_flag() {
        let sse = response_with_content_type(
            http::StatusCode::OK,
            Some("text/event-stream;charset=utf-8"),
        );
        assert!(is_sse_response(&sse, false));

        // 网关忽略 stream: true 时回的 JSON（无论标成什么）仍按整包解析用量。
        for content_type in ["application/json", "text/plain"] {
            let response = response_with_content_type(http::StatusCode::OK, Some(content_type));
            assert!(!is_sse_response(&response, true), "{content_type}");
        }
    }

    #[test]
    fn stream_request_error_without_content_type_stays_buffered() {
        let response = response_with_content_type(http::StatusCode::BAD_REQUEST, None);
        assert!(!is_sse_response(&response, true));
    }

    #[test]
    fn test_strip_sse_field_accepts_optional_space() {
        assert_eq!(
            super::strip_sse_field("data: {\"ok\":true}", "data"),
            Some("{\"ok\":true}")
        );
        assert_eq!(
            super::strip_sse_field("data:{\"ok\":true}", "data"),
            Some("{\"ok\":true}")
        );
        assert_eq!(
            super::strip_sse_field("event: message_start", "event"),
            Some("message_start")
        );
        assert_eq!(
            super::strip_sse_field("event:message_start", "event"),
            Some("message_start")
        );
        assert_eq!(super::strip_sse_field("id:1", "data"), None);
    }

    #[test]
    fn test_strip_hop_by_hop_response_headers_removes_standard_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::CONNECTION,
            axum::http::HeaderValue::from_static("keep-alive"),
        );
        headers.insert(
            axum::http::header::HeaderName::from_static("keep-alive"),
            axum::http::HeaderValue::from_static("timeout=5"),
        );
        headers.insert(
            axum::http::header::TRANSFER_ENCODING,
            axum::http::HeaderValue::from_static("chunked"),
        );
        headers.insert(
            axum::http::header::HeaderName::from_static("proxy-connection"),
            axum::http::HeaderValue::from_static("keep-alive"),
        );
        headers.insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        );
        headers.insert(
            axum::http::header::CONTENT_LENGTH,
            axum::http::HeaderValue::from_static("12"),
        );

        strip_hop_by_hop_response_headers(&mut headers);

        assert!(!headers.contains_key(axum::http::header::CONNECTION));
        assert!(!headers.contains_key("keep-alive"));
        assert!(!headers.contains_key(axum::http::header::TRANSFER_ENCODING));
        assert!(!headers.contains_key("proxy-connection"));
        assert_eq!(
            headers.get(axum::http::header::CONTENT_TYPE),
            Some(&axum::http::HeaderValue::from_static("application/json"))
        );
        assert_eq!(
            headers.get(axum::http::header::CONTENT_LENGTH),
            Some(&axum::http::HeaderValue::from_static("12"))
        );
    }

    #[test]
    fn test_strip_hop_by_hop_response_headers_removes_connection_listed_extensions() {
        let mut headers = HeaderMap::new();
        headers.append(
            axum::http::header::CONNECTION,
            axum::http::HeaderValue::from_static("x-trace-hop, x-debug-hop"),
        );
        headers.append(
            axum::http::header::CONNECTION,
            axum::http::HeaderValue::from_static("upgrade"),
        );
        headers.insert(
            axum::http::header::HeaderName::from_static("x-trace-hop"),
            axum::http::HeaderValue::from_static("trace"),
        );
        headers.insert(
            axum::http::header::HeaderName::from_static("x-debug-hop"),
            axum::http::HeaderValue::from_static("debug"),
        );
        headers.insert(
            axum::http::header::UPGRADE,
            axum::http::HeaderValue::from_static("websocket"),
        );
        headers.insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/event-stream"),
        );

        strip_hop_by_hop_response_headers(&mut headers);

        assert!(!headers.contains_key(axum::http::header::CONNECTION));
        assert!(!headers.contains_key("x-trace-hop"));
        assert!(!headers.contains_key("x-debug-hop"));
        assert!(!headers.contains_key(axum::http::header::UPGRADE));
        assert_eq!(
            headers.get(axum::http::header::CONTENT_TYPE),
            Some(&axum::http::HeaderValue::from_static("text/event-stream"))
        );
    }

    fn build_state(db: Arc<Database>) -> ProxyState {
        ProxyState::for_test(db)
    }

    #[tokio::test]
    async fn diagnostics_bind_the_existing_deduplication_id() {
        let db = Arc::new(Database::memory().unwrap());
        let state = build_state(db);
        let diagnostics = super::super::diagnostics::DiagnosticHandle::isolated(false);
        let usage = TokenUsage {
            message_id: Some("msg-diagnostics".into()),
            input_tokens: 1,
            ..Default::default()
        };
        log_usage_internal(
            &state,
            "provider",
            rust_decimal::Decimal::ONE.into(),
            false,
            "claude",
            "m",
            "m",
            "m",
            None,
            usage,
            1,
            None,
            false,
            200,
            None,
            None,
            Some(diagnostics.clone()),
            None,
        )
        .await;
        assert!(diagnostics.snapshot("session:msg-diagnostics").is_some());
    }

    fn seed_pricing(db: &Database) -> Result<(), AppError> {
        let conn = crate::database::lock_conn!(db.conn);
        conn.execute(
            "INSERT OR REPLACE INTO model_pricing (model_id, display_name, input_cost_per_million, output_cost_per_million)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params!["resp-model", "Resp Model", "1.0", "0"],
        )
        .map_err(|e| AppError::Database(e.to_string()))?;
        conn.execute(
            "INSERT OR REPLACE INTO model_pricing (model_id, display_name, input_cost_per_million, output_cost_per_million)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params!["req-model", "Req Model", "2.0", "0"],
        )
        .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(())
    }

    fn insert_provider(
        db: &Database,
        id: &str,
        app_type: &str,
        meta: ProviderMeta,
    ) -> Result<(), AppError> {
        let meta_json =
            serde_json::to_string(&meta).map_err(|e| AppError::Database(e.to_string()))?;
        let conn = crate::database::lock_conn!(db.conn);
        conn.execute(
            "INSERT INTO providers (id, app_type, name, settings_config, meta)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, app_type, "Test Provider", "{}", meta_json],
        )
        .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(())
    }

    #[tokio::test]
    async fn test_log_usage_ignores_legacy_multiplier_and_provider_overrides(
    ) -> Result<(), AppError> {
        let db = Arc::new(Database::memory()?);
        let app_type = "claude";

        db.set_pricing_model_source(&AppType::Claude, "response")
            .await?;
        seed_pricing(&db)?;
        {
            // 旧版写下的全局倍率仍留在列里，新版不再读取
            let conn = crate::database::lock_conn!(db.conn);
            conn.execute(
                "UPDATE proxy_config SET default_cost_multiplier = '1.5' WHERE app_type = ?1",
                [app_type],
            )
            .map_err(|e| AppError::Database(e.to_string()))?;
        }

        // 旧版的供应商级覆盖仍在 meta 里（给旧设备往返保留），新版不再读取
        let meta = ProviderMeta {
            cost_multiplier: Some("2".to_string()),
            pricing_model_source: Some("request".to_string()),
            ..ProviderMeta::default()
        };
        insert_provider(&db, "provider-1", app_type, meta)?;

        let state = build_state(db.clone());
        let usage = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            model: None,
            message_id: None,
        };

        log_usage_internal(
            &state,
            "provider-1",
            rust_decimal::Decimal::ONE.into(),
            false,
            app_type,
            "resp-model",
            "req-model",
            "req-model",
            None,
            usage,
            10,
            None,
            false,
            200,
            None,
            None,
            None,
            None,
        )
        .await;

        let conn = crate::database::lock_conn!(db.conn);
        let (total_cost, cost_multiplier): (String, String) = conn
            .query_row(
                "SELECT total_cost_usd, cost_multiplier
                 FROM proxy_request_logs WHERE provider_id = ?1",
                ["provider-1"],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| AppError::Database(e.to_string()))?;

        assert_eq!(Decimal::from_str(&cost_multiplier).unwrap(), Decimal::ONE);
        // 按全局的「返回模型」计价：resp-model $1/M，不乘倍率
        assert_eq!(
            Decimal::from_str(&total_cost).unwrap(),
            Decimal::from_str("1").unwrap()
        );
        Ok(())
    }

    /// Antigravity 只记能和会话日志对上 ID 的成功请求（genai 的 `labels`），而且要有 Token；
    /// 别的留给会话导入，免得记两遍或把会话里的那一步挡掉。
    #[tokio::test]
    async fn agy_usage_is_logged_only_under_the_session_log_id() -> Result<(), AppError> {
        let db = Arc::new(Database::memory()?);
        let state = build_state(db.clone());
        let usage = TokenUsage {
            input_tokens: 10,
            output_tokens: 2,
            ..Default::default()
        };
        for (id, usage) in [
            (None, usage.clone()),
            (Some("agy:s:2"), TokenUsage::default()),
            (Some("agy:s:4"), usage),
        ] {
            log_usage_internal(
                &state,
                "packy",
                rust_decimal::Decimal::ONE.into(),
                false,
                "agy",
                "gemini-4-argon",
                "gemini-4-argon",
                "gemini-4-argon",
                None,
                usage,
                10,
                None,
                true,
                200,
                Some("session".into()),
                None,
                None,
                id.map(str::to_string),
            )
            .await;
        }
        let conn = crate::database::lock_conn!(db.conn);
        let ids: Vec<String> = conn
            .prepare("SELECT request_id FROM proxy_request_logs")
            .and_then(|mut stmt| {
                stmt.query_map([], |row| row.get(0))?
                    .collect::<Result<_, _>>()
            })
            .map_err(|e| AppError::Database(e.to_string()))?;
        assert_eq!(ids, ["agy:s:4"]);
        Ok(())
    }

    #[tokio::test]
    async fn agy_gateway_usage_without_session_id_keeps_quota_without_duplicate_logs(
    ) -> Result<(), AppError> {
        let db = Arc::new(Database::memory()?);
        let state = build_state(db.clone());
        for logging in [true, false] {
            {
                let conn = crate::database::lock_conn!(db.conn);
                conn.execute(
                    "UPDATE proxy_config SET enable_logging = ?1",
                    [i64::from(logging)],
                )?;
            }
            for _ in 0..2 {
                log_usage_internal(
                    &state,
                    "relay",
                    rust_decimal::Decimal::ONE.into(),
                    false,
                    "agy",
                    "model",
                    "model",
                    "model",
                    None,
                    TokenUsage {
                        message_id: Some(format!("agy-openai-{logging}")),
                        input_tokens: 10,
                        output_tokens: 2,
                        ..Default::default()
                    },
                    10,
                    None,
                    false,
                    200,
                    None,
                    Some("key-agy".into()),
                    None,
                    None,
                )
                .await;
            }
        }
        let conn = crate::database::lock_conn!(db.conn);
        let diagnostics: i64 =
            conn.query_row("SELECT COUNT(*) FROM proxy_request_logs", [], |row| {
                row.get(0)
            })?;
        let (rows, tokens): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), SUM(billable_tokens) FROM forkdb.gateway_usage_ledger WHERE gateway_key_id = 'key-agy'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(diagnostics, 0);
        assert_eq!((rows, tokens), (2, 24));
        Ok(())
    }

    #[tokio::test]
    async fn test_request_pricing_mode_anchors_to_outbound_model() -> Result<(), AppError> {
        let db = Arc::new(Database::memory()?);
        let app_type = "claude";

        db.set_pricing_model_source(&AppType::Claude, "request")
            .await?;
        seed_pricing(&db)?;
        {
            let conn = crate::database::lock_conn!(db.conn);
            conn.execute(
                "INSERT OR REPLACE INTO model_pricing (model_id, display_name, input_cost_per_million, output_cost_per_million)
                 VALUES ('outbound-model', 'Outbound Model', '4.0', '0')",
                [],
            )
            .map_err(|e| AppError::Database(e.to_string()))?;
        }

        insert_provider(&db, "provider-3", app_type, ProviderMeta::default())?;

        let state = build_state(db.clone());
        let usage = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            model: None,
            message_id: None,
        };

        // 路由接管场景：客户端请求 req-model（$2/M），代理实际发出 outbound-model
        // （$4/M），上游回显 resp-model。「按请求计价」必须锚定实际发出的模型。
        log_usage_internal(
            &state,
            "provider-3",
            rust_decimal::Decimal::ONE.into(),
            false,
            app_type,
            "resp-model",
            "req-model",
            "outbound-model",
            None,
            usage,
            10,
            None,
            false,
            200,
            None,
            None,
            None,
            None,
        )
        .await;

        let conn = crate::database::lock_conn!(db.conn);
        let (model, request_model, total_cost): (String, String, String) = conn
            .query_row(
                "SELECT model, request_model, total_cost_usd
                 FROM proxy_request_logs WHERE provider_id = ?1",
                ["provider-3"],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| AppError::Database(e.to_string()))?;

        // model / request_model 列不受计价锚点影响
        assert_eq!(model, "resp-model");
        assert_eq!(request_model, "req-model");
        // 按 outbound-model（$4/M）计价，而不是 req-model（$2/M）或 resp-model（$1/M）
        assert_eq!(
            Decimal::from_str(&total_cost).unwrap(),
            Decimal::from_str("4").unwrap()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_claude_desktop_inherits_claude_pricing_source() -> Result<(), AppError> {
        use crate::proxy::usage::logger::UsageLogger;

        let db = Arc::new(Database::memory()?);

        // proxy_config 没有 claude-desktop 行；它的计费模式必须继承 claude，
        // 而不是静默落回工厂默认（response）
        db.set_pricing_model_source(&AppType::Claude, "request")
            .await?;

        let logger = UsageLogger::new(&db);
        let source = logger.resolve_pricing_model_source("claude-desktop");

        assert_eq!(source, "request");
        Ok(())
    }

    // #7818 回归闸门：使用量写入必须离开异步执行器线程。
    // Database 全局只有单把 std::sync::Mutex<Connection>，先让专用线程占住
    // 这把锁模拟慢盘/竞争。修复前，log_usage_internal 会在当前 tokio worker
    // 上同步等锁，单线程（current_thread）运行时被整个卡死，下方的心跳
    // sleep 只能在锁释放（约 500ms）后才会醒来；修复后写入走阻塞线程池，
    // sleep 照常在 100ms 触发。
    #[tokio::test]
    async fn log_usage_write_does_not_block_the_async_runtime() -> Result<(), AppError> {
        use std::thread;
        use std::time::{Duration, Instant};

        let db = Arc::new(Database::memory()?);
        let app_type = "claude";

        db.set_pricing_model_source(&AppType::Claude, "response")
            .await?;
        seed_pricing(&db)?;
        insert_provider(&db, "provider-busy", app_type, ProviderMeta::default())?;

        let state = build_state(db.clone());
        let usage = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            model: None,
            message_id: None,
        };

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let blocker_db = db.clone();
        let blocker = thread::spawn(move || {
            let _guard = blocker_db.conn.lock().expect("占锁失败");
            locked_tx.send(()).expect("通知占锁失败");
            // 无论被测代码走哪条路径都定时释放，测试不会挂死
            thread::sleep(Duration::from_millis(500));
        });
        locked_rx.recv().expect("接收占锁通知失败");

        let writer = tokio::spawn(async move {
            log_usage_internal(
                &state,
                "provider-busy",
                rust_decimal::Decimal::ONE.into(),
                false,
                app_type,
                "resp-model",
                "req-model",
                "req-model",
                None,
                usage,
                10,
                None,
                false,
                200,
                None,
                None,
                None,
                None,
            )
            .await;
        });

        let start = Instant::now();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let heartbeat = start.elapsed();
        blocker.join().expect("占锁线程 panic");
        writer.await.expect("使用量写入任务 panic");

        assert!(
            heartbeat < Duration::from_millis(300),
            "使用量写入阻塞了异步执行器 {heartbeat:?}（应移到阻塞线程池执行）"
        );

        // 锁释放后记录最终仍要落库
        let conn = crate::database::lock_conn!(db.conn);
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_request_logs WHERE provider_id = ?1",
                ["provider-busy"],
                |row| row.get(0),
            )
            .map_err(|e| AppError::Database(e.to_string()))?;
        assert_eq!(count, 1);
        Ok(())
    }

    /// Gemini `alt=sse` 流式响应（Antigravity 等 Gemini 客户端）经透传流后，
    /// 尾 chunk 的 usageMetadata 必须能被收集并解析成 token usage。
    #[tokio::test]
    async fn gemini_sse_stream_feeds_collector_and_parses_usage() {
        use crate::proxy::handler_config::GEMINI_PARSER_CONFIG;
        use crate::proxy::usage::parser::TokenUsage;
        use futures::StreamExt;

        let sse_body = concat!(
            "data: {\"responseId\":\"resp_1\",\"modelVersion\":\"gemini-3.8-flash\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"he\"}]}}]}\n\n",
            "data: {\"responseId\":\"resp_1\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"llo\"}]}}]}\n\n",
            "data: {\"responseId\":\"resp_1\",\"candidates\":[],\"usageMetadata\":{\"promptTokenCount\":258,\"totalTokenCount\":277,\"cachedContentTokenCount\":160}}\n\n",
        );

        let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collector = SseUsageCollector::new(
            std::time::Instant::now(),
            GEMINI_PARSER_CONFIG.stream_event_filter,
            {
                let collected = collected.clone();
                move |events, _| {
                    *collected.lock().unwrap() = events;
                }
            },
        );

        let stream = futures::stream::iter(vec![Ok::<_, std::io::Error>(
            sse_body.as_bytes().to_vec().into(),
        )]);
        let passthrough = create_logged_passthrough_stream_with_terminal_hook(
            stream,
            "test",
            Some(collector),
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
        );
        futures::pin_mut!(passthrough);
        while let Some(chunk) = passthrough.next().await {
            chunk.expect("passthrough chunk");
        }

        let events = collected.lock().unwrap().clone();
        assert_eq!(
            events.len(),
            2,
            "含 modelVersion 的首 chunk 与含 usageMetadata 的尾 chunk 都应被收集: {events:?}"
        );
        let usage =
            TokenUsage::from_gemini_stream_chunks(&events).expect("Gemini 流式 usage 应可解析");
        assert_eq!(usage.input_tokens, 258);
        assert_eq!(usage.output_tokens, 19);
        assert_eq!(usage.cache_read_tokens, 160);
        assert_eq!(usage.model.as_deref(), Some("gemini-3.8-flash"));
        assert_eq!(usage.message_id.as_deref(), Some("resp_1"));
    }

    #[tokio::test]
    async fn sse_usage_collector_bounds_events_and_preserves_head_and_tail() {
        let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collector = SseUsageCollector::new(std::time::Instant::now(), None, {
            let collected = collected.clone();
            move |events, _| {
                *collected.lock().unwrap() = events;
            }
        });

        let total = 1200usize;
        collector
            .push(serde_json::json!({
                "type": "message_start",
                "index": 0,
                "message": {
                    "id": "msg_1",
                    "model": "claude-sonnet-4-5",
                    "usage": { "input_tokens": 123 }
                }
            }))
            .await;
        for i in 1..(total - 1) {
            collector
                .push(serde_json::json!({
                    "type": "content_block_delta",
                    "index": i
                }))
                .await;
        }
        collector
            .push(serde_json::json!({
                "type": "message_delta",
                "index": total - 1,
                "usage": { "output_tokens": 45 }
            }))
            .await;

        collector.finish().await;

        let events = collected.lock().unwrap().clone();
        assert_eq!(events.len(), MAX_HEAD_USAGE_EVENTS + MAX_TAIL_USAGE_EVENTS);
        let retained_indices: Vec<usize> = events
            .iter()
            .map(|e| e["index"].as_u64().unwrap() as usize)
            .collect();
        let expected_head: Vec<usize> = (0..MAX_HEAD_USAGE_EVENTS).collect();
        let expected_tail: Vec<usize> = ((total - MAX_TAIL_USAGE_EVENTS)..total).collect();
        assert_eq!(&retained_indices[..MAX_HEAD_USAGE_EVENTS], expected_head);
        assert_eq!(&retained_indices[MAX_HEAD_USAGE_EVENTS..], expected_tail);

        let usage = TokenUsage::from_claude_stream_events(&events).expect("usage parsed");
        assert_eq!(usage.input_tokens, 123);
        assert_eq!(usage.output_tokens, 45);
        assert_eq!(usage.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(usage.message_id.as_deref(), Some("msg_1"));
    }

    #[tokio::test]
    async fn logged_passthrough_stream_keeps_client_bytes_and_resumes_after_overflow() {
        let head = Bytes::from("data: {\"type\":\"message_start\"}\n\n");
        let blob = "a".repeat(2048);
        let giant_event = Bytes::from(format!("data: {{\"blob\":\"{blob}\"}}\n\n"));
        let tail = Bytes::from("data: {\"type\":\"message_delta\"}\n\n");
        let done = Bytes::from("data: [DONE]\n\n");
        let expected_len = head.len() + giant_event.len() + tail.len() + done.len();

        let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collector = SseUsageCollector::new(std::time::Instant::now(), None, {
            let collected = collected.clone();
            move |events, _| {
                *collected.lock().unwrap() = events;
            }
        });

        let upstream = futures::stream::iter(vec![
            Ok::<_, std::io::Error>(head),
            Ok(giant_event),
            Ok(tail),
            Ok(done),
        ]);
        let passthrough = create_logged_passthrough_stream_with_max_pending_bytes(
            upstream,
            "test",
            Some(collector),
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
            None,
            1024,
        );
        futures::pin_mut!(passthrough);
        let mut client_bytes = 0usize;
        while let Some(chunk) = passthrough.next().await {
            client_bytes += chunk.expect("client passthrough chunk").len();
        }

        assert_eq!(client_bytes, expected_len);
        let events = collected.lock().unwrap().clone();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["type"], "message_start");
        assert_eq!(events[1]["type"], "message_delta");
    }

    #[tokio::test]
    async fn logged_passthrough_stream_collects_large_image_generation_completed_usage() {
        use crate::proxy::handler_config::codex_stream_usage_event_filter;

        let b64_image = "A".repeat(5 * 1024 * 1024);
        let mut payload = String::with_capacity(5 * 1024 * 1024 + 256);
        payload.push_str("event: image_generation.completed\n");
        payload.push_str("data: {\"type\":\"image_generation.completed\",\"b64_json\":\"");
        payload.push_str(&b64_image);
        payload.push_str("\",\"usage\":{\"input_tokens\":120,\"output_tokens\":450}}\n\n");
        let expected_len = payload.len();
        let chunks: Vec<Result<Bytes, std::io::Error>> = payload
            .as_bytes()
            .chunks(64 * 1024)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect();

        let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collector = SseUsageCollector::new(
            std::time::Instant::now(),
            Some(codex_stream_usage_event_filter),
            {
                let collected = collected.clone();
                move |events, _| {
                    *collected.lock().unwrap() = events;
                }
            },
        );

        let passthrough = create_logged_passthrough_stream_with_terminal_hook(
            futures::stream::iter(chunks),
            "test",
            Some(collector),
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
        );
        futures::pin_mut!(passthrough);
        let mut client_bytes = 0usize;
        while let Some(chunk) = passthrough.next().await {
            client_bytes += chunk.expect("client passthrough chunk").len();
        }

        assert_eq!(client_bytes, expected_len);
        let events = collected.lock().unwrap().clone();
        assert_eq!(events.len(), 1);
        let usage = TokenUsage::from_codex_stream_events_auto(&events).expect("usage parsed");
        assert_eq!(usage.input_tokens, 120);
        assert_eq!(usage.output_tokens, 450);
    }

    #[tokio::test]
    async fn logged_passthrough_stream_rewrites_claude_model_after_usage_collection() {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"grok-4.5-build-free\",\"content\":[],\"usage\":{\"input_tokens\":100,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"sig_keep\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":25}}\n\n",
        );
        // 故意按小字节切分，验证跨 chunk 半包 JSON 能正确重组与改写
        let chunks: Vec<Result<Bytes, std::io::Error>> = sse
            .as_bytes()
            .chunks(19)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();

        let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collector = SseUsageCollector::new(
            std::time::Instant::now(),
            Some(crate::proxy::handler_config::claude_stream_usage_event_filter),
            {
                let collected = collected.clone();
                move |events, _| {
                    *collected.lock().unwrap() = events;
                }
            },
        );

        let stream = create_logged_passthrough_stream_with_model_rewrite(
            futures::stream::iter(chunks),
            "Claude",
            Some(collector),
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
            Some("claude-fable-5".to_string()),
        );
        futures::pin_mut!(stream);
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk.expect("rewritten SSE chunk"));
        }
        let emitted = String::from_utf8(out).expect("valid utf8 SSE");

        // 客户端收到的是改写后的 client request model，且 thinking/signature 完整保留
        assert!(emitted.contains("\"model\":\"claude-fable-5\""));
        assert!(!emitted.contains("grok-4.5-build-free"));
        assert!(emitted.contains("\"signature\":\"sig_keep\""));

        // usage 收集器看到的仍是上游真实 model，计费与日志不受改写影响
        let events = collected.lock().unwrap().clone();
        let usage = TokenUsage::from_claude_stream_events(&events).expect("usage parsed");
        assert_eq!(usage.model.as_deref(), Some("grok-4.5-build-free"));
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.output_tokens, 25);
    }

    #[tokio::test]
    async fn codex_proxy_bills_reported_tier_before_request_for_json_and_sse() {
        use crate::app_config::AppType;
        use crate::mode::stack::StackTarget;
        use crate::provider::Provider;
        use crate::proxy::handler_config::CODEX_PARSER_CONFIG;
        use http_body_util::BodyExt;
        use serde_json::json;

        let model = "gpt-6.3-astra";
        for (stream, requested, reported, factor) in [
            (false, "priority", Some("default"), 1.0),
            (true, "default", Some("priority"), 2.0),
            (true, "priority", None, 2.0),
        ] {
            let db = Arc::new(Database::memory().unwrap());
            let state = build_state(db.clone());
            state.config.write().await.enable_logging = true;
            let request = json!({"model":model,"stream":stream,"service_tier":requested});
            let ctx = RequestContext::new(
                &state,
                &request,
                &HeaderMap::new(),
                AppType::Codex,
                "Codex",
                "codex",
                Some(StackTarget {
                    provider: Provider::with_id("p1".into(), "P1".into(), json!({}), None),
                    upstream_model: model.into(),
                    original_model: model.into(),
                }),
                None,
            )
            .await
            .unwrap();
            let mut response = json!({"model":model,"usage":{"input_tokens":272001,
                "input_tokens_details":{"cached_tokens":272000},"output_tokens":10,"total_tokens":272011}});
            if let Some(tier) = reported {
                response["service_tier"] = json!(tier);
            }
            let mut headers = HeaderMap::new();
            if stream {
                let event = json!({"type":"response.completed","response":response});
                headers.insert("content-type", "text/event-stream".parse().unwrap());
                let upstream = ProxyResponse::buffered(
                    http::StatusCode::OK,
                    headers,
                    Bytes::from(format!("data: {event}\n\ndata: [DONE]\n\n")),
                );
                let result =
                    handle_streaming(upstream, &ctx, &state, &CODEX_PARSER_CONFIG, None).await;
                result.into_body().collect().await.unwrap();
            } else {
                headers.insert("content-type", "application/json".parse().unwrap());
                let upstream = ProxyResponse::buffered(
                    http::StatusCode::OK,
                    headers,
                    Bytes::from(response.to_string()),
                );
                handle_non_streaming(upstream, &ctx, &state, &CODEX_PARSER_CONFIG, None)
                    .await
                    .unwrap();
            }
            let (multiplier, cost): (f64,f64) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let row = db.conn.lock().unwrap().query_row(
                        "SELECT CAST(cost_multiplier AS REAL), CAST(total_cost_usd AS REAL) FROM proxy_request_logs",
                        [], |row| Ok((row.get(0)?,row.get(1)?)));
                    if let Ok(row) = row { break row; }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            assert_eq!(multiplier, factor);
            assert_eq!(cost, 0.218216 * factor);
        }
    }

    #[tokio::test]
    async fn handle_streaming_strips_content_length_on_rewrite_and_skips_encoded_stream() {
        use crate::app_config::AppType;
        use crate::database::Database;
        use crate::mode::stack::StackTarget;
        use crate::provider::Provider;
        use crate::proxy::handler_context::RequestContext;
        use crate::proxy::server::ProxyState;
        use http_body_util::BodyExt;

        let state = ProxyState::for_test(Arc::new(Database::memory().unwrap()));
        state.config.write().await.enable_logging = false;
        let request = serde_json::json!({ "model": "claude-fable-5", "stream": true });
        let ctx = RequestContext::new(
            &state,
            &request,
            &HeaderMap::new(),
            AppType::Claude,
            "Claude",
            "claude",
            Some(StackTarget {
                provider: Provider::with_id("p1".into(), "P1".into(), serde_json::json!({}), None),
                upstream_model: "grok-4.5-build-free".into(),
                original_model: "claude-fable-5".into(),
            }),
            None,
        )
        .await
        .unwrap();

        let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"grok-4.5-build-free\",\"role\":\"assistant\",\"content\":[]}}\n\n";
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/event-stream".parse().unwrap());
        headers.insert("content-length", sse.len().to_string().parse().unwrap());
        let resp = handle_streaming(
            ProxyResponse::buffered(http::StatusCode::OK, headers, Bytes::from(sse)),
            &ctx,
            &state,
            &crate::proxy::handler_config::CLAUDE_PARSER_CONFIG,
            None,
        )
        .await;
        assert!(resp.headers().get("content-length").is_none());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("\"model\":\"claude-fable-5\""));
        assert!(!text.contains("grok-4.5-build-free"));

        // 压缩流（带 content-encoding）跳过改写，原样透传字节与头
        let raw_encoded = Bytes::from_static(b"\x1f\x8b\x08\x00fake-gzip-bytes");
        let mut encoded_headers = HeaderMap::new();
        encoded_headers.insert("content-type", "text/event-stream".parse().unwrap());
        encoded_headers.insert("content-encoding", "gzip".parse().unwrap());
        let encoded_resp = handle_streaming(
            ProxyResponse::buffered(http::StatusCode::OK, encoded_headers, raw_encoded.clone()),
            &ctx,
            &state,
            &crate::proxy::handler_config::CLAUDE_PARSER_CONFIG,
            None,
        )
        .await;
        assert_eq!(encoded_resp.headers()["content-encoding"], "gzip");
        let encoded_out = encoded_resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(encoded_out, raw_encoded);
    }

    #[tokio::test]
    async fn handle_non_streaming_rewrites_claude_model_and_strips_content_length() {
        use crate::app_config::AppType;
        use crate::database::Database;
        use crate::mode::stack::StackTarget;
        use crate::provider::Provider;
        use crate::proxy::handler_context::RequestContext;
        use crate::proxy::server::ProxyState;
        use http_body_util::BodyExt;

        let state = ProxyState::for_test(Arc::new(Database::memory().unwrap()));
        state.config.write().await.enable_logging = false;
        let request = serde_json::json!({ "model": "claude-fable-5", "stream": false });
        let ctx = RequestContext::new(
            &state,
            &request,
            &HeaderMap::new(),
            AppType::Claude,
            "Claude",
            "claude",
            Some(StackTarget {
                provider: Provider::with_id("p1".into(), "P1".into(), serde_json::json!({}), None),
                upstream_model: "grok-4.5-build-free".into(),
                original_model: "claude-fable-5".into(),
            }),
            None,
        )
        .await
        .unwrap();

        let body = serde_json::json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "grok-4.5-build-free",
            "content": [
                { "type": "thinking", "thinking": "reason", "signature": "sig_1" },
                { "type": "text", "text": "ok" }
            ],
            "usage": { "input_tokens": 10, "output_tokens": 5 }
        })
        .to_string();
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("content-length", body.len().to_string().parse().unwrap());

        let resp = handle_non_streaming(
            ProxyResponse::buffered(http::StatusCode::OK, headers, Bytes::from(body)),
            &ctx,
            &state,
            &crate::proxy::handler_config::CLAUDE_PARSER_CONFIG,
            None,
        )
        .await
        .unwrap();
        assert!(resp.headers().get("content-length").is_none());
        let out_bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let out_json: Value = serde_json::from_slice(&out_bytes).unwrap();
        assert_eq!(out_json["model"], "claude-fable-5");
        assert_eq!(out_json["content"][0]["signature"], "sig_1");
    }

    #[tokio::test]
    async fn logged_passthrough_stream_switches_to_raw_passthrough_after_message_start() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        let upstream = async_stream::stream! {
            while let Some(item) = rx.recv().await {
                yield item;
            }
        };
        let stream = create_logged_passthrough_stream_with_model_rewrite(
            upstream,
            "Claude",
            None,
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
            Some("claude-fable-5".to_string()),
        );
        futures::pin_mut!(stream);

        tx.send(Ok(Bytes::from(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"grok-4.5-build-free\"}}\n\n",
        )))
        .await
        .unwrap();
        let first = stream.next().await.unwrap().unwrap();
        let first_text = String::from_utf8(first.to_vec()).unwrap();
        assert!(first_text.contains("\"model\":\"claude-fable-5\""));

        // 单行心跳注释（无尾随空行）必须在 message_start 后立刻透传，不能卡在缓冲区等待空行或 EOF
        tx.send(Ok(Bytes::from(": keepalive\n"))).await.unwrap();
        let keepalive = tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .expect("keepalive should not stall")
            .unwrap()
            .unwrap();
        assert_eq!(keepalive, Bytes::from(": keepalive\n"));

        drop(tx);
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn logged_passthrough_stream_preserves_split_multibyte_utf8_across_passthrough_handoff() {
        let full = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"grok-4.5-build-free\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"中文\"}}\n\n",
        );
        let zhong_start = full.find('中').unwrap();
        // Cut chunk 1 right after the first byte of '中' (mid-UTF-8 character)
        let split_at = zhong_start + 1;
        let chunk1 = Bytes::copy_from_slice(&full.as_bytes()[..split_at]);
        let chunk2 = Bytes::copy_from_slice(&full.as_bytes()[split_at..]);

        let stream = create_logged_passthrough_stream_with_model_rewrite(
            futures::stream::iter(vec![Ok::<_, std::io::Error>(chunk1), Ok(chunk2)]),
            "Claude",
            None,
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs: 0,
                loop_guard: false,
            },
            None,
            None,
            Some("claude-fable-5".to_string()),
        );
        futures::pin_mut!(stream);
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk.expect("stream chunk"));
        }
        let emitted = String::from_utf8(out).expect("output must remain valid UTF-8");
        assert!(emitted.contains("\"model\":\"claude-fable-5\""));
        assert!(!emitted.contains("grok-4.5-build-free"));
        assert!(emitted.contains("\"text\":\"中文\""));
        assert!(!emitted.contains('\u{FFFD}'));
    }
}
