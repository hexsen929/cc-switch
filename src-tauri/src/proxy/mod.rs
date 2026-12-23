//! 代理服务器模块
//!
//! 提供本地HTTP代理服务，支持多Provider故障转移和请求透传

pub mod body_filter;
mod browser_guard;
pub mod cache_injector;
pub mod circuit_breaker;
mod classifier_guard;
mod codex_models_passthrough;
pub(crate) mod codex_quota_protection;
pub(crate) mod content_encoding;
mod context_usage;
pub mod copilot_auto_session;
pub mod copilot_optimizer;
pub mod diagnostics;
pub mod error;
pub mod error_mapper;
pub(crate) mod failover_switch;
pub(crate) mod forwarder;
pub mod gateway_auth;
pub mod gemini_url;
pub mod handler_config;
pub mod handler_context;
mod handlers;
pub mod http_client;
pub mod hyper_client;
pub mod intent_routing;
pub(crate) mod json_canonical;
pub mod log_codes;
pub(crate) mod loopback_probe;
pub mod magpie_agent_effort;
pub mod magpie_extensions;
pub mod magpie_privacy_manager;
pub mod magpie_privacy_plugins;
pub mod media_sanitizer;
pub mod model_mapper;
pub mod opaque_state_rectifier;
pub mod pii_redaction;
pub mod plugin_tools_mcp;
pub mod privacy_filter;
pub mod provider_plugin_packages;
pub mod provider_plugin_rpc;
pub mod provider_plugins;
pub mod provider_router;
pub mod providers;
pub mod reliability;
pub mod request_middleware;
pub mod request_rewrite;
pub mod response_middleware;
pub mod response_processor;
pub(crate) mod route_activity;
pub(crate) mod server;
pub mod session;
pub mod smart_intent;
pub(crate) mod sse;
pub(crate) mod switch_lock;
pub mod thinking_budget_rectifier;
pub mod thinking_optimizer;
pub mod thinking_rectifier;
pub(crate) mod tool_media;
pub(crate) mod types;
pub(crate) mod upstream_guard;
pub(crate) mod upstream_pool;
pub(crate) mod upstream_stream_mode;
pub mod usage;

#[cfg(test)]
mod tests_issue_7271;
#[cfg(test)]
mod tests_upstream_stream_mode;

pub use circuit_breaker::CircuitBreakerConfig;
pub use error::ProxyError;
pub use session::extract_session_id;
