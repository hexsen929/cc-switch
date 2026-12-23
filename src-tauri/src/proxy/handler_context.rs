//! 请求上下文模块
//!
//! 提供请求生命周期的上下文管理，封装通用初始化逻辑

use crate::app_config::AppType;
use crate::mode::stack::StackTarget;
use crate::provider::Provider;
use crate::proxy::{
    extract_session_id,
    forwarder::RequestForwarder,
    server::ProxyState,
    types::{
        AppProxyConfig, CopilotOptimizerConfig, OptimizerConfig, PrivacyFilterConfig,
        RectifierConfig,
    },
    ProxyError,
};
use axum::http::HeaderMap;
use futures::StreamExt;
use std::time::Instant;

/// 流式超时配置
#[derive(Debug, Clone, Copy)]
pub struct StreamingTimeoutConfig {
    /// 首字节超时（秒），0 表示禁用
    pub first_byte_timeout: u64,
    /// 静默期超时（秒），0 表示禁用
    pub idle_timeout: u64,
    /// Fork：上游静默时发 SSE keep-alive 注释的间隔（秒），0 表示关闭。
    pub keepalive_secs: u64,
    /// Fork：流式死循环检测并切断。
    pub loop_guard: bool,
}

#[derive(Clone)]
pub(crate) struct MagpieGatewayRun {
    inner: std::sync::Arc<MagpieGatewayRunInner>,
}

pub(crate) struct MagpieGatewayRunInner {
    pub plugin_id: String,
    pub request_id: String,
    pub host: crate::proxy::provider_plugin_rpc::ProviderPluginRpcHost,
}

impl MagpieGatewayRun {
    pub(crate) fn new(
        plugin_id: String,
        request_id: String,
        host: crate::proxy::provider_plugin_rpc::ProviderPluginRpcHost,
    ) -> Self {
        Self {
            inner: std::sync::Arc::new(MagpieGatewayRunInner {
                plugin_id,
                request_id,
                host,
            }),
        }
    }
}

impl std::ops::Deref for MagpieGatewayRun {
    type Target = MagpieGatewayRunInner;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Drop for MagpieGatewayRunInner {
    fn drop(&mut self) {
        let plugin_id = self.plugin_id.clone();
        let host = self.host.clone();
        let request_id = self.request_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                log::debug!("[Magpie hooks] finishing request run for {plugin_id}");
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    host.call(
                        "plugin.gateway.finish",
                        serde_json::json!({ "requestId": request_id }),
                    ),
                )
                .await;
            });
        }
    }
}

/// 请求上下文
///
/// 贯穿整个请求生命周期，包含：
/// - 计时信息
/// - 应用级代理配置（per-app）
/// - 选中的 Provider 列表（用于故障转移）
/// - 请求模型名称
/// - 日志标签
/// - Session ID（用于日志关联）
pub struct RequestContext {
    /// Process-local observation handle; usage IDs are bound without changing deduplication.
    pub diagnostics: Option<crate::proxy::diagnostics::DiagnosticHandle>,
    /// 请求开始时间
    pub start_time: Instant,
    /// 应用级代理配置（per-app，包含重试次数和超时配置）
    pub app_config: AppProxyConfig,
    /// 选中的 Provider（故障转移链的第一个）
    pub provider: Provider,
    /// 完整的 Provider 列表（用于故障转移）
    providers: Vec<Provider>,
    /// 请求开始时的"当前供应商"（用于判断是否需要同步 UI/托盘）
    ///
    /// 这里使用验证后的有效 current provider，优先本地 settings，缺失时 fallback 到数据库。
    /// 代理模式下如果实际使用的 provider 与此不一致，会触发切换以确保 UI 始终准确。
    pub current_provider_id: String,
    pub(crate) route_revision: u64,
    /// 请求中的模型名称
    pub request_model: String,
    /// 客户端显式请求的思考强度；缺省时不推断。
    pub reasoning_effort: Option<String>,
    /// 实际发往上游的模型名（路由接管/模型映射后的真值，forward 成功后回填）。
    ///
    /// usage 归因的兜底顺序：上游响应回显 → outbound_model → request_model。
    /// 不能直接用 request_model 兜底：接管场景下它是映射前的客户端别名。
    pub outbound_model: Option<String>,
    /// Fallback for Codex responses that do not report the tier actually served.
    pub(crate) requested_fast: bool,
    /// 日志标签（如 "Claude"、"Codex"、"Gemini"）
    pub tag: &'static str,
    /// 应用类型字符串（如 "claude"、"codex"、"gemini"）
    pub app_type_str: &'static str,
    /// 应用类型（预留，目前通过 app_type_str 使用）
    pub app_type: AppType,
    /// Session ID（从客户端请求提取或新生成）
    pub session_id: String,
    /// Session ID 是否由客户端提供。生成的 UUID 不能作为上游缓存 key，否则每个请求都会换 key。
    pub session_client_provided: bool,
    /// 整流器配置
    pub rectifier_config: RectifierConfig,
    /// 优化器配置
    pub optimizer_config: OptimizerConfig,
    /// Copilot 优化器配置
    pub copilot_optimizer_config: CopilotOptimizerConfig,
    /// 用户可编程 onRequest 中间件配置（Fork 扩展，默认关闭）
    pub request_middleware: crate::proxy::request_middleware::RequestMiddlewareConfig,
    /// 声明式请求改写预设（Fork 扩展，无代码「现成中间件」，默认关闭）
    pub request_rewrite: crate::proxy::request_rewrite::RequestRewriteConfig,
    /// 意图路由指定的上游模型，与供应商别名映射独立。
    pub intent_model: Option<String>,
    smart_targets: Vec<super::smart_intent::Target>,
    /// 响应侧可编程中间件（Fork 扩展，onResponse / onEvent，默认关闭）
    pub response_middleware: crate::proxy::response_middleware::ResponseMiddlewareConfig,
    /// 出站请求脱敏（Fork 扩展，PII / secret redaction，默认关闭）
    pub pii_redaction: crate::proxy::pii_redaction::PiiRedactionConfig,
    /// 代理可靠性三件套（Fork 扩展，keep-alive / loop-guard / non-API→failover，默认关闭）
    pub reliability: crate::proxy::reliability::ReliabilityConfig,
    /// 订阅内多账号故障转移开关（Fork 扩展，默认关闭）
    pub subscription_account_failover: bool,
    /// 隐私过滤器配置
    pub privacy_filter_config: PrivacyFilterConfig,
    /// Validated Provider plugin registry snapshot for this request.
    pub provider_plugin_registry: crate::proxy::provider_plugins::ProviderPluginRegistry,
    /// Ephemeral session-scoped placeholder map. Never serialized or logged.
    pub reversible_mask: Option<crate::proxy::privacy_filter::ReversibleMask>,
    /// Stack 模型的请求（`mode::stack`）：直达 Stack 里的那一家，不读也不写任何路由状态。
    pub is_stack: bool,
    /// Fork：命中的局域网网关密钥 id（非环回且带有效 key 时存在）。用于把本次请求的用量
    /// 归因到该密钥，供 per-key 配额窗口（Slice D）统计。环回免 key 请求为 None。
    pub gateway_key_id: Option<String>,
    /// Gateway package runs opened by the shared Magpie request hook. These
    /// request-local IDs carry hook state through response/event callbacks.
    pub(crate) magpie_gateway_runs: Vec<MagpieGatewayRun>,
    /// Chat passthrough matches Magpie's contract by removing its private
    /// `magpie_search` extension field before returning the response.
    pub(crate) strip_magpie_search_cards: bool,
    /// Bounded request snapshot available to Magpie onResponse callbacks.
    pub(crate) magpie_gateway_request: Option<serde_json::Value>,
    /// 用量记录用这个 ID，不按响应现算。Antigravity 的 genai 请求由 `labels` 拼出
    /// `agy:<会话>:<步骤>`，和会话日志导入的 ID 一样，两边才不会各记一份。
    pub usage_request_id: Option<String>,
}

impl RequestContext {
    /// 创建请求上下文
    ///
    /// # Arguments
    /// * `state` - 代理服务器状态
    /// * `body` - 请求体 JSON
    /// * `headers` - 请求头（用于提取 Session ID）
    /// * `app_type` - 应用类型
    /// * `tag` - 日志标签
    /// * `app_type_str` - 应用类型字符串
    /// * `stack` - Stack 模型的目标（请求体里的 `model` 已换成上游名）
    /// * `authed` - 命中的局域网网关密钥（非环回且带有效 key 时存在）；用于 per-key caps 校验。
    ///   环回免 key 请求为 `None` → 不受限，与改造前行为一致。
    ///
    /// # Errors
    /// 返回 `ProxyError` 如果 Provider 选择失败，或网关密钥 caps 不允许本次请求（403）
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        state: &ProxyState,
        body: &serde_json::Value,
        headers: &HeaderMap,
        app_type: AppType,
        tag: &'static str,
        app_type_str: &'static str,
        stack: Option<StackTarget>,
        authed: Option<&crate::proxy::gateway_auth::AuthedKey>,
    ) -> Result<Self, ProxyError> {
        Self::new_with_model_override(
            state,
            body,
            headers,
            app_type,
            tag,
            app_type_str,
            stack,
            authed,
            None,
            true,
        )
        .await
    }

    /// Auxiliary API operations (images, compaction and counting) must not
    /// disclose their input or pay for an independent intent classification.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn new_for_operation(
        state: &ProxyState,
        body: &serde_json::Value,
        headers: &HeaderMap,
        app_type: AppType,
        tag: &'static str,
        app_type_str: &'static str,
        stack: Option<StackTarget>,
        authed: Option<&super::gateway_auth::AuthedKey>,
        user_chat: bool,
    ) -> Result<Self, ProxyError> {
        Self::new_with_model_override(
            state,
            body,
            headers,
            app_type,
            tag,
            app_type_str,
            stack,
            authed,
            None,
            user_chat,
        )
        .await
    }

    /// Gemini names its model in the URL. Resolve it before routing and gateway
    /// caps, without trusting or injecting an unrelated JSON `model` field.
    pub async fn new_for_gemini(
        state: &ProxyState,
        body: &serde_json::Value,
        headers: &HeaderMap,
        uri: &axum::http::Uri,
        authed: Option<&crate::proxy::gateway_auth::AuthedKey>,
    ) -> Result<Self, ProxyError> {
        let model = extract_gemini_model_from_path(uri.path());
        Self::new_with_model_override(
            state,
            body,
            headers,
            AppType::Gemini,
            "Gemini",
            "gemini",
            None,
            authed,
            Some(model.as_deref().unwrap_or("unknown")),
            uri.path().ends_with(":generateContent")
                || uri.path().ends_with(":streamGenerateContent"),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn new_with_model_override(
        state: &ProxyState,
        body: &serde_json::Value,
        headers: &HeaderMap,
        app_type: AppType,
        tag: &'static str,
        app_type_str: &'static str,
        stack: Option<StackTarget>,
        authed: Option<&crate::proxy::gateway_auth::AuthedKey>,
        model_override: Option<&str>,
        user_chat: bool,
    ) -> Result<Self, ProxyError> {
        let start_time = Instant::now();
        let route_revision = state.db.route_revision(&app_type);

        // 从数据库读取应用级代理配置（per-app）
        let mut app_config = state
            .db
            .get_proxy_config_for_app(&app_type)
            .await
            .map_err(|e| ProxyError::DatabaseError(e.to_string()))?;

        let app = app_type.clone();
        let needs_route = stack.is_none();
        let check_stack = needs_route && app_config.auto_failover_enabled;
        let (
            rectifier_config,
            optimizer_config,
            copilot_optimizer_config,
            privacy_filter_config,
            (current_provider, queue),
            stack_mode,
        ) = state
            .db
            .run_blocking(move |db| {
                let stack_mode = check_stack && crate::mode::stack::stack_mode_now(&app);
                let providers = if needs_route {
                    crate::mode::current::routing_providers(db, &app, check_stack && !stack_mode)?
                } else {
                    (None, Vec::new())
                };
                Ok((
                    db.get_rectifier_config().unwrap_or_default(),
                    db.get_optimizer_config().unwrap_or_default(),
                    db.get_copilot_optimizer_config().unwrap_or_default(),
                    db.get_privacy_filter_config().unwrap_or_default(),
                    providers,
                    stack_mode,
                ))
            })
            .await
            .map_err(|e| ProxyError::DatabaseError(e.to_string()))?;
        let provider_plugin_registry = state
            .db
            .get_provider_plugin_registry()
            .map_err(|error| ProxyError::DatabaseError(error.to_string()))?;

        // Fork 扩展：读取用户 onRequest 中间件配置（关闭时跳过脚本读取，省一次 DB 访问）
        let request_middleware = {
            let enabled = state
                .db
                .get_request_middleware_enabled(app_type_str)
                .unwrap_or(false);
            let script = if enabled {
                state
                    .db
                    .get_request_middleware_script(app_type_str)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            crate::proxy::request_middleware::RequestMiddlewareConfig { enabled, script }
        };

        // Fork 扩展：读取声明式请求改写预设（默认空配置/关闭；坏数据回落默认，fail-safe）
        let request_rewrite = state
            .db
            .get_request_rewrite_config(app_type_str)
            .unwrap_or_default();
        let mut intent_model = None;
        let mut smart = None;

        // Fork 扩展：读取响应侧中间件配置（默认空配置/两钩子关闭；坏数据回落默认，fail-safe）
        let response_middleware = state
            .db
            .get_response_middleware_config(app_type_str)
            .unwrap_or_default();

        // Fork 扩展：读取出站请求脱敏配置（默认关闭；坏数据回落默认，fail-open）
        let pii_redaction = state
            .db
            .get_pii_redaction_config(app_type_str)
            .unwrap_or_default();

        // Fork 扩展：读取代理可靠性配置（默认全关；坏数据回落默认）
        let reliability = state
            .db
            .get_reliability_config(app_type_str)
            .unwrap_or_default();

        // Fork 扩展：读取「订阅内多账号故障转移」开关（默认关闭）
        let subscription_account_failover = state
            .db
            .get_subscription_account_failover_enabled(app_type_str)
            .unwrap_or(false);

        // 提取 Session ID
        let session_result = extract_session_id(headers, body, app_type_str);
        let session_id = session_result.session_id;
        let reversible_mask = if privacy_filter_config.enabled
            && privacy_filter_config.restore_reversible
        {
            let mask = if session_result.client_provided {
                let user_agent = headers
                    .get(http::header::USER_AGENT)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("unknown-agent");
                let caller = authed
                    .map(|key| key.id.as_str().to_owned())
                    .unwrap_or_else(|| format!("loopback:{user_agent}"));
                let namespace = reversible_namespace(app_type_str, &caller, &session_id);
                crate::proxy::privacy_filter::session_mask(&namespace)
            } else {
                Ok(crate::proxy::privacy_filter::ReversibleMask::new())
            }
            .map_err(|error| {
                ProxyError::Internal(format!("reversible privacy session unavailable: {error:?}"))
            })?;
            Some(mask)
        } else {
            None
        };

        log::debug!(
            "[{}] Session ID: {} (from {:?}, client_provided: {})",
            tag,
            session_id,
            session_result.source,
            session_result.client_provided
        );

        let is_stack = stack.is_some();
        let tracing = state.config.try_read().is_ok_and(|c| c.enable_logging);
        let mut observations = Vec::new();
        let mut selection_reason = if is_stack { "stack" } else { "current" };
        let (mut provider, mut providers, current_provider_id, request_model) = match stack {
            Some(target) => {
                // Stack 模型：只发往 Stack 里的那一家，不读代理路由、不经熔断器选家。按「单家、
                // 不转移」处理：换成有效副本，转发和读响应两个阶段都从这里取，超时和重试
                // 跟着关掉（见 `create_forwarder`）。
                app_config.auto_failover_enabled = false;
                log::debug!(
                    "[{}] Stacked model {} → provider {}, upstream model {}, session: {}",
                    tag,
                    target.original_model,
                    target.provider.name,
                    target.upstream_model,
                    session_id
                );
                let current_provider_id = target.provider.id.clone();
                (
                    target.provider.clone(),
                    vec![target.provider],
                    current_provider_id,
                    target.original_model,
                )
            }
            None => {
                let current_provider_id = current_provider
                    .as_ref()
                    .map(|provider| provider.id.clone())
                    .unwrap_or_default();

                // Gemini's URI model is authoritative; other protocols use JSON.
                let request_model = model_override
                    .or_else(|| body.get("model").and_then(|m| m.as_str()))
                    .unwrap_or("unknown")
                    .to_string();

                // Fork 扩展：意图路由（默认关闭、fail-safe）。命中则把目标 provider 软置顶为
                // 失败转移链 P1，可选改写上游模型；未命中/关闭/目标不存在 → 原样走，零行为变化。
                let intent_cfg = state
                    .db
                    .get_intent_routing_config(app_type_str)
                    .unwrap_or_default();
                let intent_target: Option<Provider> = if intent_cfg.is_active() {
                    let has_anthropic_beta = headers.contains_key("anthropic-beta");
                    // 当前本地时间（供「时间窗」谓词用）。chrono::Local 在生产可用；纯函数侧只收上下文。
                    let time_ctx = {
                        use chrono::{Datelike, Timelike};
                        let now = chrono::Local::now();
                        crate::proxy::intent_routing::TimeContext {
                            weekday_mon0: now.weekday().num_days_from_monday() as u8,
                            minute_of_day: (now.hour() * 60 + now.minute()) as u16,
                        }
                    };
                    crate::proxy::intent_routing::pick(
                        &intent_cfg,
                        body,
                        has_anthropic_beta,
                        &request_model,
                        Some(time_ctx),
                    )
                    .and_then(|rule| {
                        match state
                            .db
                            .get_provider_by_id(&rule.target_provider_id, &app_type)
                        {
                            Ok(Some(target)) => {
                                // 模型是独立路由结果，在构造上游协议与 URL 前应用。
                                if let Some(m) = rule.model.as_deref().filter(|m| !m.is_empty()) {
                                    intent_model = Some(m.to_string());
                                }
                                log::debug!(
                                    "[{}] 意图路由命中规则「{}」→ 置顶 provider {}",
                                    tag,
                                    rule.name,
                                    target.name
                                );
                                Some(target)
                            }
                            // 目标不存在/读取失败 → 静默回落默认路由
                            _ => None,
                        }
                    })
                } else {
                    None
                };

                if user_chat
                    && intent_target.is_none()
                    && intent_cfg.enabled
                    && authed.is_none()
                    && !stack_mode
                    && !headers.contains_key(super::smart_intent::MARKER)
                    && body.get("safeguards").is_none()
                    && !headers
                        .get("anthropic-beta")
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.contains("dangerous-tool-use"))
                    && matches!(app_type, AppType::Codex | AppType::Claude | AppType::Gemini)
                {
                    smart = intent_cfg.smart.filter(|cfg| {
                        cfg.enabled
                            && cfg.valid()
                            && !(matches!(app_type, AppType::Claude)
                                && super::intent_routing::is_compact(body))
                    });
                }

                // 意图命中时，把「当前供应商」与其 id 都对齐到目标：既作为链头候选，又避免
                // 成功回答后被误判为「发生故障转移」而 churn 托盘；未命中保持原值。
                let (routing_current, current_provider_id) = match &intent_target {
                    Some(target) => (Some(target.clone()), target.id.clone()),
                    None => (current_provider, current_provider_id),
                };

                // Stack 模式不做故障转移：只发往默认那家，和故障转移关着时一样跳过熔断器选家；
                // 队列留着，回到路由模式恢复。故障转移本来就关着时不用读模式。
                selection_reason = if stack_mode {
                    "stack"
                } else if intent_target.is_some() {
                    "intent"
                } else if app_config.auto_failover_enabled {
                    "queue"
                } else {
                    "current"
                };
                let providers = if stack_mode {
                    app_config.auto_failover_enabled = false;
                    vec![routing_current.ok_or(ProxyError::NoProvidersConfigured)?]
                } else {
                    // 使用共享的 ProviderRouter 选择 Provider（熔断器状态跨请求保持）
                    // 注意：只在这里调用一次，结果传递给 forwarder，避免重复消耗 HalfOpen 名额。
                    // 只有客户端提供的稳定 session 才参与会话粘性；自生成的 UUID 每轮都变，
                    // 不能作为粘性键（否则同一对话每轮都被当成新会话）。
                    let sticky_session = if session_result.client_provided {
                        Some(session_id.as_str())
                    } else {
                        None
                    };
                    let mut selected = state
                        .provider_router
                        .select_providers_from_snapshot(
                            &app_type,
                            routing_current,
                            queue,
                            app_config.auto_failover_enabled,
                            sticky_session,
                            |p, reason| {
                                if tracing && observations.len() < 24 {
                                    observations.push((
                                        p.name.chars().take(128).collect::<String>(),
                                        reason,
                                    ));
                                }
                            },
                        )
                        .await
                        .map_err(|e| match e {
                            crate::error::AppError::AllProvidersCircuitOpen => {
                                ProxyError::AllProvidersCircuitOpen
                            }
                            crate::error::AppError::NoProvidersConfigured => {
                                ProxyError::NoProvidersConfigured
                            }
                            _ => ProxyError::DatabaseError(e.to_string()),
                        })?;
                    // 意图命中：把目标置顶为 P1（已在链中则前移，否则插到最前），其余作为降级尾。
                    // 失败转移开启时 ProviderRouter 的链路来自队列、不保证含目标，这里补齐置顶，
                    // 同时保留熔断/失败转移语义（后续家仍可降级）。
                    if let Some(target) = &intent_target {
                        match selected.iter().position(|p| p.id == target.id) {
                            Some(0) => {}
                            Some(pos) => {
                                let hit = selected.remove(pos);
                                selected.insert(0, hit);
                            }
                            None => selected.insert(0, target.clone()),
                        }
                    }
                    selected
                };

                let provider = providers
                    .first()
                    .cloned()
                    .ok_or(ProxyError::NoAvailableProvider)?;

                log::debug!(
                    "[{}] Provider: {}, model: {}, failover chain: {} providers, session: {}",
                    tag,
                    provider.name,
                    request_model,
                    providers.len(),
                    session_id
                );
                (provider, providers, current_provider_id, request_model)
            }
        };

        // Fork 扩展：局域网网关 per-key caps 校验（在转发/凭证替换之前返回 403）。
        // 仅携带 AuthedKey 的非环回请求受限；环回免 key 请求 authed=None → 不校验，与改造前一致。
        // 各维度「空允许表 = 不限」。provider 维度把失败转移链收敛到允许集合，杜绝经 failover
        // 触达未授权 provider。
        if let Some(ak) = authed {
            let deny = |reason: String| -> ProxyError {
                log::warn!("[{tag}] 网关密钥 {} caps 拒绝：{reason}", ak.id);
                ProxyError::Forbidden(reason)
            };
            if !ak.app_allowed(app_type_str) {
                return Err(deny(format!(
                    "gateway key not allowed to access app '{app_type_str}'"
                )));
            }
            if !request_model.is_empty() && !ak.permits_model(&request_model) {
                return Err(deny(format!(
                    "gateway key not allowed to use model '{request_model}'"
                )));
            }
            if !ak.allowed_providers.is_empty() {
                let previous = providers.first().map(|p| p.id.clone());
                providers.retain(|p| ak.provider_allowed(&p.id));
                if previous.as_deref() != providers.first().map(|p| p.id.as_str()) {
                    selection_reason = "keyScope";
                }
                match providers.first().cloned() {
                    Some(p) => provider = p,
                    None => {
                        return Err(deny(
                            "gateway key not allowed to use any currently available provider"
                                .to_string(),
                        ))
                    }
                }
            }

            // Fork 扩展：per-key 配额窗口（Slice D）。仅当配置了窗口 + 至少一个上限时才查库。
            // 判定「本窗口已累计用量 >= 上限」→ 429（带 Retry-After = 距窗口重置的秒数）。
            // 读库失败 fail-open（不阻断正常请求）。当前请求的用量在其完成后才记账，故这是
            // 「达到上限后拦截后续请求」的语义，跨界的那一次请求仍放行。
            if ak.limit_tokens.is_some() || ak.limit_cost_usd.is_some() {
                if let Some((window_start, window_reset)) =
                    crate::proxy::gateway_auth::quota_window_bounds_now(&ak.limit_window)
                {
                    let (used_tokens, used_cost) = state
                        .db
                        .sum_gateway_key_usage(&ak.id, window_start)
                        .unwrap_or((0, 0.0));
                    let over_tokens = ak.limit_tokens.is_some_and(|lim| used_tokens >= lim);
                    let over_cost = ak.limit_cost_usd.is_some_and(|lim| used_cost >= lim);
                    if over_tokens || over_cost {
                        let now = chrono::Utc::now().timestamp();
                        let retry_after_secs = (window_reset - now).max(1) as u64;
                        let dimension = if over_tokens { "token" } else { "cost" };
                        log::warn!(
                            "[{tag}] 网关密钥 {} 配额超限（{dimension}，窗口 {}）→ 429",
                            ak.id,
                            ak.limit_window
                        );
                        return Err(ProxyError::RateLimited {
                            retry_after_secs,
                            message: format!(
                                "gateway key quota exceeded ({dimension} limit, window '{}')",
                                ak.limit_window
                            ),
                        });
                    }
                }
            }
        }

        let diagnostics = state
            .config
            .try_read()
            .ok()
            .filter(|config| config.enable_logging)
            .map(|_| {
                let capture = state
                    .db
                    .get_setting(crate::proxy::diagnostics::CAPTURE_SETTING)
                    .ok()
                    .flatten()
                    .as_deref()
                    == Some("true");
                crate::proxy::diagnostics::DiagnosticHandle::new(capture, pii_redaction.clone())
            });
        if let Some(d) = &diagnostics {
            for (name, reason) in observations {
                d.route(&name, reason);
            }
        }
        let mut ctx = Self {
            diagnostics,
            start_time,
            app_config,
            provider,
            providers,
            current_provider_id,
            route_revision,
            request_model,
            reasoning_effort: super::usage::reasoning::reasoning_effort(body),
            outbound_model: None,
            requested_fast: app_type_str == "codex"
                && super::usage::codex_pricing::fast_tier(body).unwrap_or(false),
            tag,
            app_type_str,
            app_type,
            session_id,
            session_client_provided: session_result.client_provided,
            rectifier_config,
            optimizer_config,
            copilot_optimizer_config,
            request_middleware,
            request_rewrite,
            intent_model,
            smart_targets: Vec::new(),
            response_middleware,
            pii_redaction,
            reliability,
            subscription_account_failover,
            privacy_filter_config,
            provider_plugin_registry,
            reversible_mask,
            is_stack,
            gateway_key_id: authed.map(|ak| ak.id.clone()),
            magpie_gateway_runs: Vec::new(),
            strip_magpie_search_cards: false,
            magpie_gateway_request: None,
            usage_request_id: None,
        };
        if let Some(cfg) = smart {
            if ctx.apply_smart(state, body, headers, &cfg).await {
                selection_reason = "smartIntent";
            }
        }
        if let Some(d) = &ctx.diagnostics {
            d.route(&ctx.provider.name, selection_reason);
        }
        Ok(ctx)
    }

    async fn apply_smart(
        &mut self,
        state: &ProxyState,
        body: &serde_json::Value,
        headers: &HeaderMap,
        cfg: &super::smart_intent::SmartConfig,
    ) -> bool {
        use super::smart_intent::{resolve, Turn};
        let Some(mut turn) = Turn::read(body) else {
            return false;
        };
        let (actor, child) = super::route_activity::intent_actor(self.app_type_str, headers, body);
        let scope = turn.bind(
            self.session_client_provided
                .then_some(self.session_id.as_str()),
            actor.as_deref(),
            child,
        );
        let plan = resolve(self, state, cfg, scope, &turn).await;
        if let Some(d) = &mut self.diagnostics {
            d.smart_intent(plan.trace);
        }
        let (targets, mut selected): (Vec<_>, Vec<_>) = plan.leaves.into_iter().unzip();
        let Some(first) = selected.first() else {
            return false;
        };
        self.smart_targets = targets;
        self.provider = first.clone();
        self.current_provider_id.clone_from(&first.id);
        if self.app_config.auto_failover_enabled {
            self.providers
                .retain(|p| !self.smart_targets.iter().any(|t| t.provider_id == p.id));
            selected.append(&mut self.providers);
        }
        self.providers = selected;
        true
    }

    /// 创建 RequestForwarder
    ///
    /// 使用共享的 ProviderRouter，确保熔断器状态跨请求保持
    ///
    /// 配置生效规则：
    /// - 故障转移开启：超时配置正常生效（0 表示禁用超时）
    /// - 故障转移关闭：超时配置不生效（全部传入 0）
    pub(crate) fn capture_magpie_gateway_request(&mut self, body: &serde_json::Value) {
        if self.magpie_gateway_runs.is_empty() {
            self.magpie_gateway_request = None;
            return;
        }
        self.magpie_gateway_request = serde_json::to_vec(body)
            .ok()
            .filter(|bytes| bytes.len() <= 1024 * 1024)
            .map(|_| body.clone());
    }

    pub fn create_forwarder(&self, state: &ProxyState) -> RequestForwarder {
        let (non_streaming_timeout, first_byte_timeout, idle_timeout) =
            if self.app_config.auto_failover_enabled {
                // 故障转移开启：使用配置的值（0 = 禁用超时）
                (
                    self.app_config.non_streaming_timeout as u64,
                    self.app_config.streaming_first_byte_timeout as u64,
                    self.app_config.streaming_idle_timeout as u64,
                )
            } else {
                // 故障转移关闭：不启用超时配置
                log::debug!(
                    "[{}] Failover disabled, timeout configs are bypassed",
                    self.tag
                );
                (0, 0, 0)
            };

        // 故障转移关闭时强制 max_retries=0（仅尝试 1 个 provider），与「不超时 + 不切换」语义一致。
        let max_retries = if self.app_config.auto_failover_enabled {
            self.app_config.max_retries
        } else {
            0
        };

        RequestForwarder::new(
            state.provider_router.clone(),
            non_streaming_timeout,
            state.status.clone(),
            state.current_providers.clone(),
            state.gemini_shadow.clone(),
            state.codex_chat_history.clone(),
            state.failover_manager.clone(),
            state.app_handle.clone(),
            self.current_provider_id.clone(),
            self.session_id.clone(),
            self.session_client_provided,
            first_byte_timeout,
            idle_timeout,
            self.rectifier_config.clone(),
            self.optimizer_config.clone(),
            self.copilot_optimizer_config.clone(),
            self.request_middleware.clone(),
            self.request_rewrite.clone(),
            self.response_middleware.clone(),
            self.pii_redaction.clone(),
            self.reliability.clone(),
            self.subscription_account_failover,
            max_retries,
        )
        .stack_request(self.is_stack)
        .intent_model(self.intent_model.clone())
        .smart_targets(self.smart_targets.clone())
        .diagnostics(self.diagnostics.clone())
        .failover_chain(self.app_config.auto_failover_enabled)
        .route_revision(self.route_revision)
        .privacy_filter(self.privacy_filter_config.clone())
        .reversible_mask(self.reversible_mask.clone())
        .provider_plugin_registry(self.provider_plugin_registry.clone())
        .magpie_agent_effort_preferences(crate::proxy::magpie_agent_effort::all())
        .magpie_gateway_runs(self.magpie_gateway_runs.clone())
        .copilot_auto_sessions(state.copilot_auto_sessions.clone())
    }

    /// Restore only this session's generated placeholders after protocol
    /// conversion. The byte-stream restorer keeps split tokens intact and
    /// never parses or rewrites JSON metadata.
    pub fn restore_response(
        &self,
        response: axum::response::Response,
    ) -> Result<axum::response::Response, ProxyError> {
        let Some(mask) = self.reversible_mask.as_ref() else {
            return Ok(response);
        };
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        // Leave compressed and non-text responses untouched. A missed token is
        // safer than changing protocol metadata or turning a valid response
        // into a proxy error.
        if response
            .headers()
            .contains_key(axum::http::header::CONTENT_ENCODING)
            || !(content_type == "text/event-stream"
                || content_type == "application/json"
                || content_type.ends_with("+json")
                || content_type.starts_with("text/"))
        {
            return Ok(response);
        }
        let (mut parts, body) = response.into_parts();
        parts.headers.remove(axum::http::header::CONTENT_LENGTH);
        let upstream = body.into_data_stream();
        let mask = mask.clone();
        let stream: std::pin::Pin<
            Box<dyn futures::Stream<Item = Result<bytes::Bytes, axum::Error>> + Send>,
        > = if content_type == "text/event-stream" {
            Box::pin(async_stream::stream! {
                futures::pin_mut!(upstream);
                let mut pending = Vec::new();
                while let Some(chunk) = upstream.next().await {
                    match chunk {
                        Ok(bytes) => {
                            pending.extend_from_slice(&bytes);
                            while let Some((start, end)) = sse_event_boundary(&pending) {
                                let event = pending.drain(..end).collect::<Vec<_>>();
                                let restored = restore_sse_event(&event, &mask);
                                yield Ok::<_, axum::Error>(restored);
                                let _ = start;
                            }
                            if pending.len() > 4 * 1024 * 1024 {
                                yield Err(axum::Error::new(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "SSE event exceeds reversible restoration limit",
                                )));
                                return;
                            }
                        }
                        Err(error) => {
                            yield Err(error);
                            return;
                        }
                    }
                }
                if !pending.is_empty() {
                    yield Ok::<_, axum::Error>(restore_sse_event(&pending, &mask));
                }
            })
        } else if content_type == "application/json" || content_type.ends_with("+json") {
            Box::pin(async_stream::stream! {
                futures::pin_mut!(upstream);
                let mut bytes = Vec::new();
                let mut failed = false;
                while let Some(chunk) = upstream.next().await {
                    match chunk {
                        Ok(chunk) => {
                            if bytes.len().saturating_add(chunk.len()) > 16 * 1024 * 1024 {
                                yield Err(axum::Error::new(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "JSON response exceeds reversible restoration limit",
                                )));
                                return;
                            }
                            bytes.extend_from_slice(&chunk);
                        }
                        Err(error) => {
                            yield Err(error);
                            failed = true;
                            break;
                        }
                    }
                }
                if failed { return; }
                let restored = restore_json_response(&bytes, &mask)
                    .unwrap_or(bytes);
                yield Ok::<_, axum::Error>(restored.into());
            })
        } else {
            Box::pin(async_stream::stream! {
                futures::pin_mut!(upstream);
                let mut restorer = match mask.restorer() {
                    Ok(restorer) => restorer,
                    Err(_) => {
                        yield Err(axum::Error::new(std::io::Error::other(
                            "reversible restoration map unavailable",
                        )));
                        return;
                    }
                };
                while let Some(chunk) = upstream.next().await {
                    match chunk {
                        Ok(bytes) => {
                            let restored = restorer.push(&bytes, false);
                            if !restored.is_empty() {
                                yield Ok::<_, axum::Error>(restored);
                            }
                        }
                        Err(error) => {
                            yield Err(error);
                            return;
                        }
                    }
                }
                let restored = restorer.push(&[], true);
                if !restored.is_empty() {
                    yield Ok::<_, axum::Error>(restored);
                }
            })
        };
        Ok(axum::response::Response::from_parts(
            parts,
            axum::body::Body::from_stream(stream),
        ))
    }

    /// Attach the tray row only after route admission. The slot also follows
    /// the final response body, including locally translated streaming bodies.
    pub(super) fn track_route(
        &mut self,
        extensions: &http::Extensions,
        headers: &HeaderMap,
        body: &serde_json::Value,
    ) {
        let ticket = super::route_activity::begin(
            extensions,
            self.app_type_str,
            &self.request_model,
            &self.provider.name,
            headers,
            body,
        );
        if let Some(handle) = self.diagnostics.as_mut() {
            handle.tray_ticket = ticket;
        }
    }

    /// 获取 Provider 列表（用于故障转移）
    ///
    /// 返回在创建上下文时已选择的 providers，避免重复调用 select_providers()
    pub fn get_providers(&self) -> &[Provider] {
        &self.providers
    }

    /// 计算请求延迟（毫秒）
    #[inline]
    pub fn latency_ms(&self) -> u64 {
        self.start_time.elapsed().as_millis() as u64
    }

    /// 获取流式超时配置
    ///
    /// 配置生效规则：
    /// - 故障转移开启：返回配置的值（0 表示禁用超时检查）
    /// - 故障转移关闭：返回 0（禁用超时检查）
    #[inline]
    pub fn streaming_timeout_config(&self) -> StreamingTimeoutConfig {
        // keep-alive / loop_guard 不随失败转移开关走——它们是独立的可靠性加固。
        let keepalive_secs = self.reliability.effective_keepalive_secs();
        let loop_guard = self.reliability.loop_guard;
        if self.app_config.auto_failover_enabled {
            // 故障转移开启：使用配置的值（0 = 禁用超时）
            StreamingTimeoutConfig {
                first_byte_timeout: self.app_config.streaming_first_byte_timeout as u64,
                idle_timeout: self.app_config.streaming_idle_timeout as u64,
                keepalive_secs,
                loop_guard,
            }
        } else {
            // 故障转移关闭：禁用流式超时检查
            StreamingTimeoutConfig {
                first_byte_timeout: 0,
                idle_timeout: 0,
                keepalive_secs,
                loop_guard,
            }
        }
    }
}

fn reversible_namespace(app: &str, caller: &str, session: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut input = Vec::new();
    for part in [app, caller, session] {
        input.extend_from_slice(&(part.len() as u64).to_be_bytes());
        input.extend_from_slice(part.as_bytes());
    }
    let digest = Sha256::digest(input);
    format!("reversible:{digest:x}")
}

/// Locate a complete SSE event in a possibly partial input buffer. The returned
/// end index includes the event delimiter so the caller can drain one event.
fn sse_event_boundary(bytes: &[u8]) -> Option<(usize, usize)> {
    let lf = bytes
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|start| (start, start + 2));
    let crlf = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|start| (start, start + 4));
    match (lf, crlf) {
        (Some(left), Some(right)) => Some(if left.0 <= right.0 { left } else { right }),
        (Some(boundary), None) | (None, Some(boundary)) => Some(boundary),
        (None, None) => None,
    }
}

fn restore_sse_event(
    event: &[u8],
    mask: &crate::proxy::privacy_filter::ReversibleMask,
) -> bytes::Bytes {
    let Ok(text) = std::str::from_utf8(event) else {
        return bytes::Bytes::copy_from_slice(event);
    };
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let data_indices: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let content = line.trim_end_matches(['\r', '\n']);
            content.strip_prefix("data:").map(|_| index)
        })
        .collect();
    if data_indices.len() != 1 {
        return bytes::Bytes::copy_from_slice(event);
    }
    let data_index = data_indices[0];
    let line = lines[data_index];
    let newline_len = if line.ends_with("\r\n") {
        2
    } else if line.ends_with('\n') {
        1
    } else {
        0
    };
    let content_end = line.len().saturating_sub(newline_len);
    let data = line[..content_end]
        .strip_prefix("data:")
        .unwrap_or_default()
        .strip_prefix(' ')
        .unwrap_or_else(|| {
            line[..content_end]
                .strip_prefix("data:")
                .unwrap_or_default()
        });
    let restored = match serde_json::from_str::<serde_json::Value>(data) {
        Ok(mut value) => {
            restore_protocol_visible_fields(&mut value, mask);
            serde_json::to_string(&value).unwrap_or_else(|_| data.to_owned())
        }
        Err(_) if data.trim_start().starts_with('{') || data.trim_start().starts_with('[') => {
            data.to_owned()
        }
        Err(_) => mask.restore_text(data).unwrap_or_else(|_| data.to_owned()),
    };
    let mut output = String::with_capacity(text.len() + restored.len());
    for (index, original) in lines.iter().enumerate() {
        if index != data_index {
            output.push_str(original);
            continue;
        }
        output.push_str("data: ");
        output.push_str(&restored);
        if newline_len > 0 {
            output.push_str(&line[content_end..]);
        }
    }
    bytes::Bytes::from(output)
}

fn restore_protocol_visible_fields(
    response: &mut serde_json::Value,
    mask: &crate::proxy::privacy_filter::ReversibleMask,
) {
    if let Some(text) = response.as_str() {
        if let Ok(restored) = mask.restore_text(text) {
            *response = serde_json::Value::String(restored);
        }
        return;
    }
    fn restore_string(
        value: &mut serde_json::Value,
        mask: &crate::proxy::privacy_filter::ReversibleMask,
    ) {
        if let Some(text) = value.as_str() {
            if let Ok(restored) = mask.restore_text(text) {
                *value = serde_json::Value::String(restored);
            }
        }
    }
    fn restore_field(
        object: &mut serde_json::Map<String, serde_json::Value>,
        name: &str,
        mask: &crate::proxy::privacy_filter::ReversibleMask,
    ) {
        if let Some(value) = object.get_mut(name) {
            restore_string(value, mask);
        }
    }
    let Some(root) = response.as_object_mut() else {
        return;
    };
    let event_type = root
        .get("type")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    restore_field(root, "output_text", mask);
    restore_content_field(root, "content", mask);
    if let Some(delta) = root.get_mut("delta") {
        match delta {
            serde_json::Value::String(_) => restore_string(delta, mask),
            serde_json::Value::Object(delta)
                if event_type.as_deref().is_some_and(|event| {
                    event.contains("output_text") || event == "content_block_delta"
                }) =>
            {
                restore_field(delta, "text", mask);
                restore_field(delta, "partial_json", mask);
            }
            _ => {}
        }
    }
    if let Some(output) = root
        .get_mut("output")
        .and_then(serde_json::Value::as_array_mut)
    {
        for item in output {
            if let Some(object) = item.as_object_mut() {
                if object.get("type").and_then(serde_json::Value::as_str) == Some("function_call") {
                    restore_field(object, "arguments", mask);
                }
                restore_content_field(object, "content", mask);
            }
        }
    }
    if let Some(choices) = root
        .get_mut("choices")
        .and_then(serde_json::Value::as_array_mut)
    {
        for choice in choices {
            let Some(choice) = choice.as_object_mut() else {
                continue;
            };
            for key in ["message", "delta"] {
                let Some(message) = choice
                    .get_mut(key)
                    .and_then(serde_json::Value::as_object_mut)
                else {
                    continue;
                };
                restore_content_field(message, "content", mask);
                if let Some(calls) = message
                    .get_mut("tool_calls")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    for call in calls {
                        if let Some(function) = call
                            .as_object_mut()
                            .and_then(|call| call.get_mut("function"))
                            .and_then(serde_json::Value::as_object_mut)
                        {
                            restore_field(function, "arguments", mask);
                        }
                    }
                }
            }
        }
    }
    if let Some(candidates) = root
        .get_mut("candidates")
        .and_then(serde_json::Value::as_array_mut)
    {
        for candidate in candidates {
            let Some(parts) = candidate
                .get_mut("content")
                .and_then(|content| content.get_mut("parts"))
                .and_then(serde_json::Value::as_array_mut)
            else {
                continue;
            };
            for part in parts {
                if let Some(part) = part.as_object_mut() {
                    restore_field(part, "text", mask);
                }
            }
        }
    }
}

fn restore_content_field(
    object: &mut serde_json::Map<String, serde_json::Value>,
    name: &str,
    mask: &crate::proxy::privacy_filter::ReversibleMask,
) {
    let Some(content) = object.get_mut(name) else {
        return;
    };
    if let Some(text) = content.as_str() {
        if let Ok(restored) = mask.restore_text(text) {
            *content = serde_json::Value::String(restored);
        }
    } else if let Some(items) = content.as_array_mut() {
        for item in items {
            let Some(block) = item.as_object_mut() else {
                continue;
            };
            let kind = block.get("type").and_then(serde_json::Value::as_str);
            if matches!(kind, Some("text" | "output_text")) {
                for field in ["text", "output_text"] {
                    if let Some(value) = block.get_mut(field) {
                        if let Some(text) = value.as_str() {
                            if let Ok(restored) = mask.restore_text(text) {
                                *value = serde_json::Value::String(restored);
                            }
                        }
                    }
                }
            } else if kind == Some("tool_use") {
                if let Some(input) = block.get_mut("input") {
                    restore_tool_input_values(input, mask);
                }
            }
        }
    }
}

fn restore_tool_input_values(
    value: &mut serde_json::Value,
    mask: &crate::proxy::privacy_filter::ReversibleMask,
) {
    match value {
        serde_json::Value::String(text) => {
            if let Ok(restored) = mask.restore_text(text) {
                *text = restored;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                restore_tool_input_values(item, mask);
            }
        }
        serde_json::Value::Object(object) => {
            for item in object.values_mut() {
                restore_tool_input_values(item, mask);
            }
        }
        _ => {}
    }
}

fn restore_json_response(
    bytes: &[u8],
    mask: &crate::proxy::privacy_filter::ReversibleMask,
) -> Option<Vec<u8>> {
    let mut response: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    restore_protocol_visible_fields(&mut response, mask);
    serde_json::to_vec(&response).ok()
}

/// Pull the Gemini model name out of an API path.
///
/// Accepts forms like `/v1beta/models/gemini-pro:generateContent`,
/// `/v1/models/gemini-1.5-flash`, `gemini/v1beta/models/<model>:streamGenerateContent`.
/// Returns `None` when no `models/<name>` segment is present.
pub(crate) fn extract_gemini_model_from_path(endpoint: &str) -> Option<String> {
    let segments: Vec<&str> = endpoint.split('/').collect();
    segments
        .iter()
        .position(|s| *s == "models")
        .and_then(|i| segments.get(i + 1).copied())
        // 防御性裁剪：即便调用方传入带 ? 或 :action 的字符串，也只保留 model id 本身
        .map(|s| s.split('?').next().unwrap_or(s))
        .map(|s| s.split(':').next().unwrap_or(s))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        extract_gemini_model_from_path, restore_json_response, restore_sse_event,
        sse_event_boundary, RequestContext,
    };
    use crate::app_config::AppType;
    use crate::database::Database;
    use crate::provider::Provider;
    use crate::proxy::{
        failover_switch::FailoverSwitchManager,
        provider_router::ProviderRouter,
        providers::{codex_chat_history::CodexChatHistoryStore, gemini_shadow::GeminiShadowStore},
        server::ProxyState,
        types::{ProxyConfig, ProxyStatus},
    };
    use axum::http::HeaderMap;
    use serde_json::json;
    use serial_test::serial;
    use std::{collections::HashMap, env, sync::Arc};
    use tempfile::TempDir;
    use tokio::sync::RwLock;

    #[test]
    fn reversible_response_restores_visible_text_and_arguments_only() {
        let mask = crate::proxy::privacy_filter::ReversibleMask::new();
        let placeholders = crate::proxy::privacy_filter::Placeholders::for_language("zh");
        let (token, _) = mask.redact_text("[REDACTED:email]", placeholders).unwrap();
        let response = json!({
            "id": token,
            "model": token,
            "choices": [{
                "message": {
                    "content": format!("hello {token}"),
                    "tool_calls": [{
                        "id": token,
                        "function": {"name": "lookup", "arguments": format!("email={token}")}
                    }]
                }
            }]
        });
        let restored: serde_json::Value = serde_json::from_slice(
            &restore_json_response(&serde_json::to_vec(&response).unwrap(), &mask).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["id"], token);
        assert_eq!(restored["model"], token);
        assert_eq!(
            restored["choices"][0]["message"]["content"],
            "hello [REDACTED:email]"
        );
        assert!(restored["choices"][0]["message"]["tool_calls"][0]["id"] == token);
        assert!(
            restored["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap()
                .contains("[REDACTED:email]")
        );

        let event = format!("data: {{\"id\":\"{token}\",\"output_text\":\"hi {token}\"}}\n\n");
        let boundary = sse_event_boundary(event.as_bytes()).unwrap();
        assert_eq!(boundary.1, event.len());
        let restored_event = restore_sse_event(event.as_bytes(), &mask);
        let restored_event = std::str::from_utf8(&restored_event).unwrap();
        assert!(restored_event.contains(&format!("\"id\":\"{token}\"")));
        assert!(restored_event.contains("hi [REDACTED:email]"));
    }

    #[test]
    fn extract_model_from_gemini_paths() {
        for (case, path, model) in [
            (
                "extract_model_with_action",
                "/v1beta/models/gemini-pro:generateContent",
                "gemini-pro",
            ),
            (
                "extract_model_with_dotted_version",
                "/v1beta/models/gemini-1.5-flash:streamGenerateContent",
                "gemini-1.5-flash",
            ),
            (
                "extract_model_without_action",
                "/v1/models/gemini-1.5-pro",
                "gemini-1.5-pro",
            ),
            (
                "extract_model_with_proxy_prefix",
                "/gemini/v1beta/models/gemini-2.0-flash:countTokens",
                "gemini-2.0-flash",
            ),
            (
                "extract_model_with_query_string",
                "/v1beta/models/gemini-pro:generateContent?key=abc",
                "gemini-pro",
            ),
            // GET /v1beta/models/<id>?key=... 无 action verb，仅靠 ':' 拆分会把 query 带进 model 名。
            // 修复后应该把 query 剥掉。
            (
                "extract_model_get_with_query_only",
                "/v1beta/models/gemini-pro?key=abc",
                "gemini-pro",
            ),
            (
                "extract_model_get_with_proxy_prefix_and_query",
                "/gemini/v1beta/models/gemini-2.0-flash?key=abc",
                "gemini-2.0-flash",
            ),
        ] {
            assert_eq!(
                extract_gemini_model_from_path(path).as_deref(),
                Some(model),
                "{case}"
            );
        }
    }

    #[test]
    fn extract_model_missing_segment() {
        assert_eq!(extract_gemini_model_from_path("/v1beta/operations"), None);
    }

    #[test]
    fn extract_model_trailing_models_segment() {
        // `/v1beta/models` (list endpoint) has no following segment → None.
        assert_eq!(extract_gemini_model_from_path("/v1beta/models"), None);
    }

    fn gemini_test_state() -> ProxyState {
        let db = Arc::new(Database::memory().unwrap());
        let provider = Provider::with_id(
            "gemini-default".into(),
            "Gemini default".into(),
            json!({"env": {"GEMINI_API_KEY": "test-key", "GOOGLE_GEMINI_BASE_URL": "https://example.test"}}),
            None,
        );
        db.save_provider(&AppType::Gemini, &provider).unwrap();
        db.set_current_provider(&AppType::Gemini, &provider.id)
            .unwrap();
        ProxyState::for_test(db)
    }

    #[tokio::test]
    #[serial]
    async fn gemini_gateway_caps_use_uri_model_before_context_creation() {
        let state = gemini_test_state();
        let key = state.db.add_gateway_key("gemini", None).unwrap();
        let mut authed = crate::proxy::gateway_auth::AuthedKey::from(&key);
        authed.allowed_models = vec!["gemini-flash".into()];
        let uri = "/v1beta/models/gemini-flash:generateContent?alt=sse"
            .parse()
            .unwrap();

        // Native bodies contain no model, and GET model-info requests have no body.
        for body in [
            json!({"contents": [{"parts": [{"text": "hi"}]}]}),
            serde_json::Value::Null,
            json!({"model": "forged-body-model", "contents": []}),
        ] {
            let ctx = RequestContext::new_for_gemini(
                &state,
                &body,
                &HeaderMap::new(),
                &uri,
                Some(&authed),
            )
            .await
            .unwrap();
            assert_eq!(ctx.request_model, "gemini-flash");
        }

        let forbidden_uri = "/v1beta/models/gemini-pro:generateContent".parse().unwrap();
        let denied = RequestContext::new_for_gemini(
            &state,
            &json!({"model": "gemini-flash", "contents": []}),
            &HeaderMap::new(),
            &forbidden_uri,
            Some(&authed),
        )
        .await;
        assert!(matches!(
            denied,
            Err(crate::proxy::ProxyError::Forbidden(_))
        ));
    }

    #[tokio::test]
    #[serial]
    async fn gemini_intent_routing_matches_uri_model() {
        let state = gemini_test_state();
        let target = Provider::with_id(
            "gemini-intent".into(),
            "Gemini intent".into(),
            json!({}),
            None,
        );
        state.db.save_provider(&AppType::Gemini, &target).unwrap();
        let config = serde_json::from_value(json!({
            "enabled": true,
            "rules": [{
                "enabled": true,
                "targetProviderId": "gemini-intent",
                "matcher": {"type": "predicate", "predicate": {"modelGlob": "gemini-flash"}}
            }]
        }))
        .unwrap();
        state
            .db
            .set_intent_routing_config("gemini", &config)
            .unwrap();
        let ctx = RequestContext::new_for_gemini(
            &state,
            &json!({"model": "ignored-body-model", "contents": []}),
            &HeaderMap::new(),
            &"/v1beta/models/gemini-flash:generateContent"
                .parse()
                .unwrap(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(ctx.request_model, "gemini-flash");
        assert_eq!(ctx.provider.id, "gemini-intent");
    }

    #[tokio::test]
    #[serial]
    async fn request_context_uses_db_current_provider_when_local_setting_missing() {
        let temp_home = TempDir::new().expect("temp home");
        let original_test_home = env::var("CC_SWITCH_TEST_HOME").ok();
        env::set_var("CC_SWITCH_TEST_HOME", temp_home.path());
        crate::settings::reload_settings().expect("reload settings");

        let db = Arc::new(Database::memory().expect("init db"));
        let provider = Provider::with_id(
            "db-current".to_string(),
            "DB Current".to_string(),
            json!({
                "auth": {
                    "OPENAI_API_KEY": "provider-key"
                },
                "config": r#"
model_provider = "db-current"
model = "gpt-5.1-codex"

[model_providers.db-current]
name = "db-current"
base_url = "https://third.example/v1"
"#
            }),
            None,
        );
        db.save_provider(&AppType::Codex, &provider)
            .expect("save provider");
        db.set_current_provider(&AppType::Codex, "db-current")
            .expect("set db current provider");
        crate::settings::set_current_provider(&AppType::Codex, None)
            .expect("clear local current provider");

        let state = ProxyState {
            db: db.clone(),
            config: Arc::new(RwLock::new(ProxyConfig::default())),
            status: Arc::new(RwLock::new(ProxyStatus::default())),
            start_time: Arc::new(RwLock::new(None)),
            current_providers: Arc::new(RwLock::new(HashMap::new())),
            provider_router: Arc::new(ProviderRouter::new(db.clone())),
            gemini_shadow: Arc::new(GeminiShadowStore::default()),
            codex_chat_history: Arc::new(CodexChatHistoryStore::default()),
            copilot_auto_sessions: Arc::default(),
            app_handle: None,
            failover_manager: Arc::new(FailoverSwitchManager::new()),
        };

        let ctx = RequestContext::new(
            &state,
            &json!({ "model": "gpt-5.1-codex" }),
            &HeaderMap::new(),
            AppType::Codex,
            "Codex",
            "codex",
            None,
            None,
        )
        .await
        .expect("build request context");

        assert_eq!(ctx.current_provider_id, "db-current");
        assert_eq!(ctx.provider.id, "db-current");

        match original_test_home {
            Some(value) => env::set_var("CC_SWITCH_TEST_HOME", value),
            None => env::remove_var("CC_SWITCH_TEST_HOME"),
        }
        crate::settings::reload_settings().expect("restore settings");
    }
}
