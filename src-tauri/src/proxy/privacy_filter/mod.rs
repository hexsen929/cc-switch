//! 隐私过滤器：请求进入上游 LLM 前脱敏 PII 与密钥
//!
//! 移植自 [packyme/privacy-filter](https://github.com/packyme/privacy-filter)（MIT License,
//! Copyright (c) 2026 PackyMe）。纯正则、无模型、O(n)。
//!
//! 两层检测：
//! - 结构化 PII（`pii`）：邮箱、手机号、身份证、银行卡（Luhn + 卡组织前缀或卡号上下文）、
//!   IPv4（不含回环 / 未指定 / 广播地址）
//! - 密钥 / 凭证（`secrets`）：gitleaks 规则集（关键词预筛）+ 上下文口令 + 香农熵兜底
//!
//! 各层产出 `(start, end, label)` 区间 → 合并去重叠 → 单遍重建文本。占位符不可逆。
//!
//! 代理侧只改写用户输入、系统提示和搜索词，不碰 thinking 块、签名、工具定义、
//! 工具调用参数和图片等二进制内容，避免破坏协议语义。工具定义的说明文字是客户端自带的
//! 固定文字，里面的示例地址（如 `noreply@anthropic.com`）会被模型照抄，不能换成占位符。
//!
//! 转发器里每次尝试过滤多遍（见 `forwarder::RequestForwarder::apply_privacy_filter`）：
//! 先在客户端格式的请求体上过滤，此时还分得清用户文本和工具结果；Copilot 清洗 / 合并工具结果后、
//! 供应商的本地 body 覆写合并前各补一遍；最后在定稿的上游请求体上过滤，兜住代理自己补进去的内容。
//! 替换结果与原文相同的命中（第一遍留下的同类占位符）不改写、不计数；原文里写着的占位符字样
//! 不享受豁免，照常检测和替换。
//!
//! 模型回复和工具结果默认也不碰：模型只拿到占位符时，Edit / apply_patch 对不上原文，
//! 整文件重写还会把占位符写回用户的真实文件。工具结果可由 `tool_results` 子开关单独打开。

mod pii;
mod secrets;

use bytes::Bytes;
use secrets::SecretDetector;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use zeroize::Zeroize;

/// 内置 gitleaks 默认规则集（上游 gitleaks/gitleaks `config/gitleaks.toml`）
const GITLEAKS_TOML: &str = include_str!("gitleaks.toml");
const REVERSIBLE_SESSION_TTL: Duration = Duration::from_secs(30 * 60);
const REVERSIBLE_SESSION_LIMIT: usize = 256;
const REVERSIBLE_ENTRY_LIMIT: usize = 128;
const REVERSIBLE_BYTES_LIMIT: usize = 64 * 1024;

/// 命中的实体类型，替换时按语言取占位符
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Email,
    Phone,
    IdCard,
    BankCard,
    Ip,
    Secret,
}

/// 一次脱敏命中的区间。`start` / `end` 为 UTF-8 字节偏移。
#[derive(Debug, Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
    kind: Kind,
}

/// 一套占位符，跟随界面语言
#[derive(Debug)]
pub struct Placeholders {
    email: &'static str,
    phone: &'static str,
    id_card: &'static str,
    bank_card: &'static str,
    ip: &'static str,
    secret: &'static str,
}

const PLACEHOLDERS_ZH: Placeholders = Placeholders {
    email: "[邮箱]",
    phone: "[电话]",
    id_card: "[身份证]",
    bank_card: "[银行卡]",
    ip: "[IP]",
    secret: "[密钥]",
};

const PLACEHOLDERS_ZH_TW: Placeholders = Placeholders {
    email: "[電子郵件]",
    phone: "[電話]",
    id_card: "[身分證]",
    bank_card: "[銀行卡]",
    ip: "[IP]",
    secret: "[金鑰]",
};

const PLACEHOLDERS_EN: Placeholders = Placeholders {
    email: "[EMAIL]",
    phone: "[PHONE]",
    id_card: "[ID_CARD]",
    bank_card: "[BANK_CARD]",
    ip: "[IP]",
    secret: "[SECRET]",
};

const PLACEHOLDERS_JA: Placeholders = Placeholders {
    email: "[メール]",
    phone: "[電話番号]",
    id_card: "[身分証]",
    bank_card: "[銀行カード]",
    ip: "[IP]",
    secret: "[シークレット]",
};

const PLACEHOLDERS_TR: Placeholders = Placeholders {
    email: "[E-POSTA]",
    phone: "[TELEFON]",
    id_card: "[KİMLİK_NO]",
    bank_card: "[BANKA_KARTI]",
    ip: "[IP]",
    secret: "[GİZLİ_ANAHTAR]",
};

impl Placeholders {
    /// 按界面语言码（en / zh / zh-TW / ja / tr）取占位符，未知语言用英文
    pub fn for_language(language: &str) -> &'static Self {
        match language {
            "zh" => &PLACEHOLDERS_ZH,
            "zh-TW" => &PLACEHOLDERS_ZH_TW,
            "ja" => &PLACEHOLDERS_JA,
            "tr" => &PLACEHOLDERS_TR,
            _ => &PLACEHOLDERS_EN,
        }
    }

    fn label(&self, kind: Kind) -> &'static str {
        match kind {
            Kind::Email => self.email,
            Kind::Phone => self.phone,
            Kind::IdCard => self.id_card,
            Kind::BankCard => self.bank_card,
            Kind::Ip => self.ip,
            Kind::Secret => self.secret,
        }
    }
}

/// 一次脱敏的结果（测试用；代理路径走 `redact_cow`，没有命中时不复制原文）
#[cfg(test)]
#[derive(Debug, Clone)]
pub struct RedactResult {
    pub redacted: String,
    pub count: usize,
}

/// 编译好的过滤器。创建后只读，可并发安全地复用。
pub struct Filter {
    secrets: SecretDetector,
}

impl Filter {
    /// 用 gitleaks TOML 规则文本创建过滤器；规则为空或解析失败时退回内置兜底规则。
    fn from_gitleaks_toml(toml_text: &str) -> Self {
        Self {
            secrets: SecretDetector::from_gitleaks_toml(toml_text),
        }
    }

    /// 合并后的命中区间（按起点升序、互不重叠）
    fn detect(&self, text: &str) -> Vec<Span> {
        let mut spans = pii::detect(text);
        spans.extend(self.secrets.detect(text));
        merge_spans(spans)
    }

    /// 检测并脱敏文本，命中处替换为 `placeholders` 里对应的占位符
    #[cfg(test)]
    pub fn redact(&self, text: &str, placeholders: &Placeholders) -> RedactResult {
        let (redacted, count) = self.redact_cow(text, placeholders);
        RedactResult {
            redacted: redacted.into_owned(),
            count,
        }
    }

    /// 检测并脱敏文本，没有命中时不复制原文
    fn redact_cow<'t>(
        &self,
        text: &'t str,
        placeholders: &Placeholders,
    ) -> (std::borrow::Cow<'t, str>, usize) {
        self.redact_cow_with_plugin_spans(text, placeholders, &[])
    }

    fn redact_cow_with_plugin_spans<'t>(
        &self,
        text: &'t str,
        placeholders: &Placeholders,
        plugin_spans: &[super::magpie_privacy_manager::PluginPrivacySpan],
    ) -> (std::borrow::Cow<'t, str>, usize) {
        let mut replacements: Vec<(usize, usize, String, bool)> = self
            .detect(text)
            .into_iter()
            .map(|span| {
                (
                    span.start,
                    span.end,
                    placeholders.label(span.kind).to_owned(),
                    false,
                )
            })
            .collect();
        replacements.extend(
            plugin_spans
                .iter()
                .filter(|span| {
                    span.start < span.end
                        && span.end <= text.len()
                        && text.is_char_boundary(span.start)
                        && text.is_char_boundary(span.end)
                        && !span.placeholder.is_empty()
                })
                .map(|span| (span.start, span.end, span.placeholder.clone(), true)),
        );
        replacements.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| right.1.cmp(&left.1)));

        // merged 已按起点升序且互不重叠，单遍重建。替换结果和原文一样的命中（例如第二遍过滤时
        // 「密码是 [密钥]」里的 [密钥] 又被上下文规则按密钥命中）不改写、不计数。只比较这一处
        // 替换结果，不按「像占位符」豁免：`password = [EMAIL]` 照样换成 [SECRET]。
        let mut out: Option<String> = None;
        let mut prev = 0;
        let mut count = 0;
        for (start, end, replacement, _) in &replacements {
            if *start < prev || replacement == &text[*start..*end] {
                continue;
            }
            let out = out.get_or_insert_with(|| String::with_capacity(text.len()));
            out.push_str(&text[prev..*start]);
            out.push_str(replacement);
            prev = *end;
            count += 1;
        }
        match out {
            None => (std::borrow::Cow::Borrowed(text), 0),
            Some(mut out) => {
                out.push_str(&text[prev..]);
                (std::borrow::Cow::Owned(out), count)
            }
        }
    }
}

/// A request/session scoped reversible mapping. The original values remain in
/// process memory only and are never serialized. Callers must keep this value
/// for the intended session and invoke `restore_text` only on user-visible
/// response text/tool-argument strings, never on JSON metadata or schemas.
#[derive(Clone, Debug)]
pub struct ReversibleMask {
    map: Arc<Mutex<ReversibleMap>>,
    last_used: Arc<Mutex<Instant>>,
}

#[derive(Default, Debug)]
struct ReversibleMap {
    entries: Vec<(String, String)>,
    bytes: usize,
}

impl Drop for ReversibleMap {
    fn drop(&mut self) {
        for (original, token) in self.entries.iter_mut() {
            original.zeroize();
            token.zeroize();
        }
        self.entries.clear();
        self.bytes = 0;
    }
}

impl Default for ReversibleMask {
    fn default() -> Self {
        Self::new()
    }
}

impl ReversibleMask {
    /// Creates a fresh isolated mapping, useful for a request without a stable
    /// client session and for tests.
    pub fn new() -> Self {
        Self {
            map: Arc::new(Mutex::new(ReversibleMap::default())),
            last_used: Arc::new(Mutex::new(Instant::now())),
        }
    }

    fn touch(&self) -> Result<(), ReversibleMaskError> {
        self.touch_with_ttl(REVERSIBLE_SESSION_TTL)
    }

    fn touch_with_ttl(&self, ttl: Duration) -> Result<(), ReversibleMaskError> {
        let now = Instant::now();
        let mut last_used = self
            .last_used
            .lock()
            .map_err(|_| ReversibleMaskError::Unavailable)?;
        if now.duration_since(*last_used) >= ttl {
            return Err(ReversibleMaskError::Expired);
        }
        *last_used = now;
        Ok(())
    }

    /// Replaces detected sensitive spans with opaque, unpredictable tokens.
    /// Repeated appearances of the same original value reuse its token.
    /// Capacity is checked before mutating the mapping so callers can fail
    /// closed without sending an unmasked body upstream.
    #[allow(dead_code)] // Convenience API retained for built-in-only callers.
    pub fn redact_text(
        &self,
        text: &str,
        placeholders: &Placeholders,
    ) -> Result<(String, usize), ReversibleMaskError> {
        self.redact_text_with_plugin_spans(text, placeholders, &[])
    }

    pub fn redact_text_with_plugin_spans(
        &self,
        text: &str,
        placeholders: &Placeholders,
        plugin_spans: &[super::magpie_privacy_manager::PluginPrivacySpan],
    ) -> Result<(String, usize), ReversibleMaskError> {
        self.touch()?;
        let mut spans: Vec<(usize, usize, String, bool)> = global()
            .detect(text)
            .into_iter()
            .map(|span| {
                (
                    span.start,
                    span.end,
                    placeholders.label(span.kind).to_owned(),
                    false,
                )
            })
            .collect();
        spans.extend(
            plugin_spans
                .iter()
                .filter(|span| {
                    span.start < span.end
                        && span.end <= text.len()
                        && text.is_char_boundary(span.start)
                        && text.is_char_boundary(span.end)
                        && !span.placeholder.is_empty()
                })
                .map(|span| (span.start, span.end, span.placeholder.clone(), true)),
        );
        spans.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| right.1.cmp(&left.1)));
        if spans.is_empty() {
            return Ok((text.to_owned(), 0));
        }

        let mut map = self
            .map
            .lock()
            .map_err(|_| ReversibleMaskError::Unavailable)?;
        for (start, _) in text.match_indices("[CCSWITCH_SECRET_") {
            let candidate_start = start + "[CCSWITCH_SECRET_".len();
            let Some(candidate) = text.get(candidate_start..candidate_start.saturating_add(33))
            else {
                continue;
            };
            if candidate.as_bytes().get(32) != Some(&b']')
                || !candidate.as_bytes()[..32].iter().all(u8::is_ascii_hexdigit)
            {
                continue;
            }
            let token = &text[start..candidate_start + 33];
            if !map.entries.iter().any(|(_, known)| known == token) {
                return Err(ReversibleMaskError::UnknownToken);
            }
        }
        let mut pending = HashMap::<String, String>::new();
        let mut replacements = Vec::new();
        let mut added_bytes = 0usize;
        let mut previous_end = 0usize;
        for (start, end, placeholder, plugin_span) in spans {
            if start < previous_end {
                continue;
            }
            previous_end = end;
            let original = &text[start..end];
            // Existing one-way placeholders are already masked and must stay
            // idempotent across the forwarder's several filtering passes.
            if placeholder == original {
                continue;
            }
            // Our own opaque token may look like a high-entropy secret to a
            // later filtering pass. Never remask a token already in this map.
            if map.entries.iter().any(|(_, token)| token == original)
                || pending.values().any(|token| token == original)
            {
                continue;
            }
            let token = map
                .entries
                .iter()
                .find(|(known, _)| known == original)
                .map(|(_, token)| token)
                .or_else(|| pending.get(original))
                .cloned()
                .unwrap_or_else(|| {
                    let token = if plugin_span {
                        placeholder.clone()
                    } else {
                        format!("[CCSWITCH_SECRET_{}]", uuid::Uuid::new_v4().simple())
                    };
                    added_bytes = added_bytes.saturating_add(original.len() + token.len());
                    pending.insert(original.to_owned(), token.clone());
                    token
                });
            replacements.push((start, end, token));
        }

        if map.entries.len().saturating_add(pending.len()) > REVERSIBLE_ENTRY_LIMIT
            || map.bytes.saturating_add(added_bytes) > REVERSIBLE_BYTES_LIMIT
        {
            return Err(ReversibleMaskError::CapacityExceeded);
        }

        if replacements.is_empty() {
            return Ok((text.to_owned(), 0));
        }
        let mut output = String::with_capacity(text.len().saturating_add(added_bytes));
        let mut cursor = 0;
        for (start, end, token) in &replacements {
            output.push_str(&text[cursor..*start]);
            output.push_str(token);
            cursor = *end;
        }
        output.push_str(&text[cursor..]);
        for (original, token) in pending {
            map.bytes = map.bytes.saturating_add(original.len() + token.len());
            map.entries.push((original, token));
        }
        Ok((output, replacements.len()))
    }

    /// Restores only exact tokens generated by this mapping. This function is
    /// intended for individual user-visible text leaves and tool-argument
    /// strings. The caller must not apply it to model names, IDs, schemas,
    /// headers or other protocol metadata.
    #[allow(dead_code)]
    pub fn restore_text(&self, text: &str) -> Result<String, ReversibleMaskError> {
        self.touch()?;
        let map = self
            .map
            .lock()
            .map_err(|_| ReversibleMaskError::Unavailable)?;
        if map.entries.is_empty() {
            return Ok(text.to_owned());
        }
        let mut tokens: Vec<_> = map
            .entries
            .iter()
            .map(|(original, token)| (token, original))
            .collect();
        tokens.sort_unstable_by_key(|(token, _)| std::cmp::Reverse(token.len()));
        let mut output = text.to_owned();
        for (token, original) in tokens {
            output = output.replace(token, original);
        }
        Ok(output)
    }

    #[allow(dead_code)] // Convenience API retained for built-in-only callers.
    pub fn redact_request_body(
        &self,
        body: &mut Value,
        placeholders: &Placeholders,
        tool_results: bool,
    ) -> Result<usize, ReversibleMaskError> {
        let redactor = Redactor {
            filter: global(),
            placeholders,
            tool_results,
            reversible: Some(self),
            plugin_spans: &HashMap::new(),
            failure: Mutex::new(None),
        };
        let count = redact_body(&redactor, body);
        if let Some(error) = redactor
            .failure
            .lock()
            .map_err(|_| ReversibleMaskError::Unavailable)?
            .take()
        {
            return Err(error);
        }
        Ok(count)
    }

    pub fn redact_request_body_with_plugin_spans(
        &self,
        body: &mut Value,
        placeholders: &Placeholders,
        tool_results: bool,
        plugin_spans: &HashMap<String, Vec<super::magpie_privacy_manager::PluginPrivacySpan>>,
    ) -> Result<usize, ReversibleMaskError> {
        let redactor = Redactor {
            filter: global(),
            placeholders,
            tool_results,
            reversible: Some(self),
            plugin_spans,
            failure: Mutex::new(None),
        };
        let count = redact_body(&redactor, body);
        if let Some(error) = redactor
            .failure
            .lock()
            .map_err(|_| ReversibleMaskError::Unavailable)?
            .take()
        {
            return Err(error);
        }
        Ok(count)
    }

    /// Copies a bounded snapshot for incremental JSON/SSE byte restoration.
    pub fn restorer(&self) -> Result<ReversibleRestorer, ReversibleMaskError> {
        self.touch()?;
        let map = self
            .map
            .lock()
            .map_err(|_| ReversibleMaskError::Unavailable)?;
        let mut replacements = Vec::with_capacity(map.entries.len());
        for (original, token) in &map.entries {
            let escaped =
                serde_json::to_string(original).map_err(|_| ReversibleMaskError::Unavailable)?;
            replacements.push((
                token.as_bytes().to_vec(),
                escaped.as_bytes()[1..escaped.len() - 1].to_vec(),
            ));
        }
        replacements.sort_unstable_by_key(|(token, _)| std::cmp::Reverse(token.len()));
        let max_token_len = replacements
            .iter()
            .map(|(token, _)| token.len())
            .max()
            .unwrap_or(0);
        Ok(ReversibleRestorer {
            replacements,
            pending: Vec::new(),
            max_token_len,
        })
    }

    #[cfg(test)]
    fn counts(&self) -> Result<(usize, usize), ReversibleMaskError> {
        let map = self
            .map
            .lock()
            .map_err(|_| ReversibleMaskError::Unavailable)?;
        Ok((map.entries.len(), map.bytes))
    }
}

/// Incremental byte-level restoration for JSON/SSE. A small tail is withheld
/// so a generated token split between transport chunks is still recognized.
pub struct ReversibleRestorer {
    replacements: Vec<(Vec<u8>, Vec<u8>)>,
    pending: Vec<u8>,
    max_token_len: usize,
}

impl Drop for ReversibleRestorer {
    fn drop(&mut self) {
        for (token, original) in &mut self.replacements {
            token.zeroize();
            original.zeroize();
        }
        self.pending.zeroize();
    }
}

impl ReversibleRestorer {
    pub fn push(&mut self, chunk: &[u8], final_chunk: bool) -> Bytes {
        if self.replacements.is_empty() {
            return Bytes::copy_from_slice(chunk);
        }
        self.pending.extend_from_slice(chunk);
        let safe_len = if final_chunk {
            self.pending.len()
        } else {
            self.pending
                .len()
                .saturating_sub(self.max_token_len.saturating_sub(1))
        };
        let mut output = Vec::with_capacity(safe_len);
        let mut cursor = 0;
        while cursor < safe_len {
            if let Some((token, original)) = self.replacements.iter().find(|(token, _)| {
                cursor + token.len() <= self.pending.len()
                    && self.pending[cursor..].starts_with(token)
            }) {
                if cursor + token.len() > safe_len {
                    break;
                }
                output.extend_from_slice(original);
                cursor += token.len();
            } else {
                output.push(self.pending[cursor]);
                cursor += 1;
            }
        }
        if final_chunk {
            self.pending.clear();
        } else if cursor > 0 {
            self.pending.drain(..cursor);
        }
        Bytes::from(output)
    }
}

static REVERSIBLE_MASK_STORE: LazyLock<ReversibleMaskStore> =
    LazyLock::new(ReversibleMaskStore::default);

pub fn session_mask(namespace: &str) -> Result<ReversibleMask, ReversibleMaskError> {
    REVERSIBLE_MASK_STORE.session(namespace)
}

/// A bounded, process-local session mapping store. `namespace` must include
/// application and caller scope, as well as a stable session identifier.
/// Session IDs alone are untrusted labels and are not authentication.
#[derive(Debug, Default)]
pub struct ReversibleMaskStore {
    sessions: Mutex<HashMap<String, StoredReversibleSession>>,
}

#[derive(Debug)]
struct StoredReversibleSession {
    mask: ReversibleMask,
    last_used: Arc<Mutex<Instant>>,
}

impl ReversibleMaskStore {
    pub fn session(&self, namespace: &str) -> Result<ReversibleMask, ReversibleMaskError> {
        if namespace.is_empty() || namespace.len() > 2048 {
            return Err(ReversibleMaskError::InvalidNamespace);
        }
        let now = Instant::now();
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| ReversibleMaskError::Unavailable)?;
        sessions.retain(|_, entry| {
            entry
                .last_used
                .lock()
                .is_ok_and(|last_used| now.duration_since(*last_used) < REVERSIBLE_SESSION_TTL)
        });
        if let Some(entry) = sessions.get_mut(namespace) {
            *entry
                .last_used
                .lock()
                .map_err(|_| ReversibleMaskError::Unavailable)? = now;
            return Ok(entry.mask.clone());
        }
        if sessions.len() >= REVERSIBLE_SESSION_LIMIT {
            if let Some(oldest) = sessions
                .iter()
                .filter_map(|(key, entry)| {
                    entry
                        .last_used
                        .lock()
                        .ok()
                        .map(|last_used| (key, *last_used))
                })
                .min_by_key(|(_, last_used)| *last_used)
                .map(|(key, _)| key.clone())
            {
                sessions.remove(&oldest);
            }
        }
        let mask = ReversibleMask::new();
        let last_used = mask.last_used.clone();
        sessions.insert(
            namespace.to_owned(),
            StoredReversibleSession {
                mask: mask.clone(),
                last_used,
            },
        );
        Ok(mask)
    }

    #[cfg(test)]
    fn len(&self) -> Result<usize, ReversibleMaskError> {
        self.sessions
            .lock()
            .map(|sessions| sessions.len())
            .map_err(|_| ReversibleMaskError::Unavailable)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReversibleMaskError {
    InvalidNamespace,
    CapacityExceeded,
    Expired,
    UnknownToken,
    Unavailable,
}

/// 丢弃无效区间并合并相交区间，确保每个命中的字节都被替换。
fn merge_spans(spans: Vec<Span>) -> Vec<Span> {
    let mut valid: Vec<Span> = spans.into_iter().filter(|s| s.start < s.end).collect();
    valid.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    let mut merged: Vec<Span> = Vec::with_capacity(valid.len());
    for s in valid {
        if let Some(last) = merged.last_mut() {
            if s.start < last.end {
                last.end = last.end.max(s.end);
                continue;
            }
        }
        merged.push(s);
    }
    merged
}

static FILTER: LazyLock<Filter> = LazyLock::new(|| {
    let filter = Filter::from_gitleaks_toml(GITLEAKS_TOML);
    let (rules, skipped) = filter.secrets.stats();
    log::info!("[PrivacyFilter] Loaded {rules} gitleaks rules ({skipped} skipped)");
    filter
});

/// 全局过滤器（首次访问时编译规则）
pub fn global() -> &'static Filter {
    &FILTER
}

/// 预热：提前编译规则，避免开关打开后的第一个请求承担编译耗时
pub fn warm_up() {
    LazyLock::force(&FILTER);
}

// ---------------------------------------------------------------------------
// 请求体改写
// ---------------------------------------------------------------------------

struct Redactor<'a> {
    filter: &'a Filter,
    placeholders: &'a Placeholders,
    /// 是否同时脱敏工具结果
    tool_results: bool,
    reversible: Option<&'a ReversibleMask>,
    plugin_spans: &'a HashMap<String, Vec<super::magpie_privacy_manager::PluginPrivacySpan>>,
    failure: Mutex<Option<ReversibleMaskError>>,
}

/// 脱敏请求体里的文本内容，返回命中数。
///
/// 覆盖 Anthropic Messages / OpenAI Chat Completions / OpenAI Responses / Gemini
/// （含 countTokens 的 `generateContentRequest` 包装）四种格式，图片生成的 `prompt`，
/// 以及 Alpha Search 的搜索词。只改写用户输入和系统提示的纯文本字段，
/// `tool_results` 为 true 时再加上工具结果。
pub fn redact_request_body(
    body: &mut Value,
    placeholders: &Placeholders,
    tool_results: bool,
) -> usize {
    redact_request_body_with_plugin_spans(body, placeholders, tool_results, &HashMap::new())
}

pub fn redact_request_body_with_plugin_spans(
    body: &mut Value,
    placeholders: &Placeholders,
    tool_results: bool,
    plugin_spans: &HashMap<String, Vec<super::magpie_privacy_manager::PluginPrivacySpan>>,
) -> usize {
    let r = Redactor {
        filter: global(),
        placeholders,
        tool_results,
        reversible: None,
        plugin_spans,
        failure: Mutex::new(None),
    };
    redact_body(&r, body)
}

/// Collect exactly the plain-text leaves the built-in request redactor can
/// inspect. Plugin helpers receive these values only, so they never inspect
/// model metadata, tool schemas, signatures or image payloads.
pub fn collect_request_texts(body: &Value, tool_results: bool) -> Vec<String> {
    fn collect_content(value: &Value, tool_results: bool, output: &mut Vec<String>) {
        match value {
            Value::String(text) => output.push(text.clone()),
            Value::Array(blocks) => {
                for block in blocks {
                    let Some(kind) = block.get("type").and_then(Value::as_str) else {
                        continue;
                    };
                    match kind {
                        "text" | "input_text" | "output_text" => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                output.push(text.to_owned());
                            }
                        }
                        "tool_result" if tool_results => {
                            if let Some(content) = block.get("content") {
                                collect_content(content, tool_results, output);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    fn collect_json_strings(value: &Value, output: &mut Vec<String>) {
        match value {
            Value::String(text) => output.push(text.clone()),
            Value::Array(values) => values
                .iter()
                .for_each(|value| collect_json_strings(value, output)),
            Value::Object(values) => values
                .values()
                .for_each(|value| collect_json_strings(value, output)),
            _ => {}
        }
    }

    let mut output = Vec::new();
    let Some(object) = body.as_object() else {
        return output;
    };
    for key in ["generateContentRequest", "generate_content_request"] {
        if let Some(inner) = object.get(key) {
            output.extend(collect_request_texts(inner, tool_results));
        }
    }
    if let Some(system) = object.get("system") {
        collect_content(system, tool_results, &mut output);
    }
    if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        for message in messages {
            if is_model_message(message)
                || (!tool_results
                    && matches!(
                        message.get("role").and_then(Value::as_str),
                        Some("tool" | "function")
                    ))
            {
                continue;
            }
            if let Some(content) = message.get("content") {
                collect_content(content, tool_results, &mut output);
            }
        }
    }
    if let Some(instructions) = object.get("instructions").and_then(Value::as_str) {
        output.push(instructions.to_owned());
    }
    if let Some(input) = object.get("input") {
        match input {
            Value::String(text) => output.push(text.clone()),
            Value::Array(items) => {
                for item in items {
                    if is_model_message(item) {
                        continue;
                    }
                    match item.get("type").and_then(Value::as_str) {
                        None | Some("message") => {
                            if let Some(content) = item.get("content") {
                                collect_content(content, tool_results, &mut output);
                            }
                        }
                        Some(
                            "function_call_output"
                            | "custom_tool_call_output"
                            | "tool_search_output",
                        ) if tool_results => {
                            if let Some(text) = item.get("output") {
                                collect_content(text, tool_results, &mut output);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(contents) = object.get("contents").and_then(Value::as_array) {
        for content in contents {
            if is_model_message(content) {
                continue;
            }
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for part in parts {
                    if part.get("thought").and_then(Value::as_bool) == Some(true)
                        || part.get("thoughtSignature").is_some()
                        || part.get("thought_signature").is_some()
                    {
                        continue;
                    }
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        output.push(text.to_owned());
                    }
                    if tool_results {
                        for key in ["functionResponse", "function_response"] {
                            if let Some(response) =
                                part.get(key).and_then(|value| value.get("response"))
                            {
                                collect_json_strings(response, &mut output);
                            }
                        }
                    }
                }
            }
        }
    }
    for key in ["systemInstruction", "system_instruction"] {
        if let Some(instruction) = object.get(key) {
            if let Some(parts) = instruction.get("parts").and_then(Value::as_array) {
                for part in parts {
                    if part.get("thought").and_then(Value::as_bool) == Some(true)
                        || part.get("thoughtSignature").is_some()
                        || part.get("thought_signature").is_some()
                    {
                        continue;
                    }
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        output.push(text.to_owned());
                    }
                }
            }
        }
    }
    if let Some(prompt) = object.get("prompt").and_then(Value::as_str) {
        output.push(prompt.to_owned());
    }
    if let Some(commands) = object.get("commands").and_then(Value::as_object) {
        for calls in commands.values().filter_map(Value::as_array) {
            for call in calls {
                if let Some(query) = call.get("q").and_then(Value::as_str) {
                    output.push(query.to_owned());
                }
            }
        }
    }
    output
}

fn redact_body(r: &Redactor, body: &mut Value) -> usize {
    let Some(obj) = body.as_object_mut() else {
        return 0;
    };
    let mut count = 0;

    // Gemini countTokens：完整的 GenerateContentRequest 包在这个字段里
    for key in ["generateContentRequest", "generate_content_request"] {
        if let Some(inner) = obj.get_mut(key) {
            count += redact_body(r, inner);
        }
    }

    // Anthropic: system（字符串或 text 块数组）
    if let Some(system) = obj.get_mut("system") {
        count += redact_content(r, system);
    }
    // Anthropic / OpenAI Chat: messages[].content
    if let Some(Value::Array(messages)) = obj.get_mut("messages") {
        for msg in messages {
            count += redact_message(r, msg);
        }
    }
    // OpenAI Responses: instructions + input
    if let Some(instructions) = obj.get_mut("instructions") {
        count += redact_string(r, instructions);
    }
    if let Some(input) = obj.get_mut("input") {
        count += redact_responses_input(r, input);
    }
    // Gemini: contents[].parts + systemInstruction.parts
    if let Some(Value::Array(contents)) = obj.get_mut("contents") {
        for content in contents {
            count += redact_gemini_content(r, content);
        }
    }
    for key in ["systemInstruction", "system_instruction"] {
        if let Some(si) = obj.get_mut(key) {
            count += redact_gemini_content(r, si);
        }
    }
    // 图片生成 / 编辑
    if let Some(prompt) = obj.get_mut("prompt") {
        count += redact_string(r, prompt);
    }
    // Codex Alpha Search：`commands.<命令>[].q`
    if let Some(Value::Object(commands)) = obj.get_mut("commands") {
        for command in commands.values_mut() {
            if let Value::Array(calls) = command {
                for call in calls {
                    if let Some(q) = call.get_mut("q") {
                        count += redact_string(r, q);
                    }
                }
            }
        }
    }
    count
}

fn redact_string(r: &Redactor, v: &mut Value) -> usize {
    let Value::String(s) = v else {
        return 0;
    };
    let plugin_spans = r.plugin_spans.get(s).map(Vec::as_slice).unwrap_or_default();
    if plugin_spans.iter().any(|span| {
        span.start >= span.end
            || span.end > s.len()
            || !s.is_char_boundary(span.start)
            || !s.is_char_boundary(span.end)
    }) {
        if let Ok(mut failure) = r.failure.lock() {
            failure.get_or_insert(ReversibleMaskError::Unavailable);
        }
        return 0;
    }
    if let Some(reversible) = r.reversible {
        let result = if plugin_spans.is_empty() {
            reversible.redact_text(s, r.placeholders)
        } else {
            reversible.redact_text_with_plugin_spans(s, r.placeholders, plugin_spans)
        };
        match result {
            Ok((redacted, count)) => {
                *s = redacted;
                count
            }
            Err(error) => {
                if let Ok(mut failure) = r.failure.lock() {
                    failure.get_or_insert(error);
                }
                0
            }
        }
    } else {
        let (redacted, count) =
            r.filter
                .redact_cow_with_plugin_spans(s, r.placeholders, plugin_spans);
        if let std::borrow::Cow::Owned(redacted) = redacted {
            *s = redacted;
        }
        count
    }
}

/// 消息是否出自模型（assistant / Gemini 的 model）。未知角色按用户文本处理，宁可多脱敏。
fn is_model_message(message: &Value) -> bool {
    matches!(
        message.get("role").and_then(Value::as_str),
        Some("assistant" | "model")
    )
}

/// Anthropic / OpenAI Chat 的一条消息。OpenAI Chat 的工具结果是 tool / function 角色的消息。
fn redact_message(r: &Redactor, msg: &mut Value) -> usize {
    let is_tool_result = matches!(
        msg.get("role").and_then(Value::as_str),
        Some("tool" | "function")
    );
    if is_model_message(msg) || (is_tool_result && !r.tool_results) {
        return 0;
    }
    msg.get_mut("content").map_or(0, |c| redact_content(r, c))
}

/// 内容字段：字符串，或内容块数组（Anthropic / OpenAI Chat / Responses 共用）。
fn redact_content(r: &Redactor, content: &mut Value) -> usize {
    match content {
        Value::String(_) => redact_string(r, content),
        Value::Array(blocks) => blocks.iter_mut().map(|b| redact_block(r, b)).sum(),
        _ => 0,
    }
}

/// 单个内容块。thinking / redacted_thinking（带签名）、tool_use、image 等一律不碰。
fn redact_block(r: &Redactor, block: &mut Value) -> usize {
    let Some(obj) = block.as_object_mut() else {
        return 0;
    };
    match obj.get("type").and_then(Value::as_str) {
        Some("text" | "input_text" | "output_text") => {
            obj.get_mut("text").map_or(0, |t| redact_string(r, t))
        }
        Some("tool_result") if r.tool_results => {
            obj.get_mut("content").map_or(0, |c| redact_content(r, c))
        }
        _ => 0,
    }
}

/// Responses API 的 input：字符串，或 item 数组。
fn redact_responses_input(r: &Redactor, input: &mut Value) -> usize {
    match input {
        Value::String(_) => redact_string(r, input),
        Value::Array(items) => items
            .iter_mut()
            .map(|item| {
                if is_model_message(item) {
                    return 0;
                }
                let Some(obj) = item.as_object_mut() else {
                    return 0;
                };
                match obj.get("type").and_then(Value::as_str) {
                    // 无 type 的 {role, content} 也是 message
                    None | Some("message") => {
                        obj.get_mut("content").map_or(0, |c| redact_content(r, c))
                    }
                    // CC Switch 自己包装的压缩摘要只是 base64，上游一解就是明文。
                    // 转成 Chat / Anthropic 时它会作为用户文字回放，这里保持同样的处理。
                    Some("compaction" | "compaction_summary" | "context_compaction") => {
                        redact_own_compaction_summary(r, obj)
                    }
                    Some("function_call_output" | "custom_tool_call_output") if r.tool_results => {
                        obj.get_mut("output").map_or(0, |o| redact_content(r, o))
                    }
                    // 工具搜索结果：结果文本跟随子开关，带出来的工具定义不碰
                    Some("tool_search_output") if r.tool_results => {
                        obj.get_mut("output").map_or(0, |o| redact_content(r, o))
                    }
                    _ => 0,
                }
            })
            .sum(),
        _ => 0,
    }
}

/// 解开 CC Switch 的压缩摘要包装，脱敏后重新包装。别家签发的真密文不碰。
fn redact_own_compaction_summary(r: &Redactor, item: &mut serde_json::Map<String, Value>) -> usize {
    use crate::proxy::providers::codex_compaction::{
        decode_compaction_summary, encode_compaction_summary,
    };
    let Some(Value::String(encrypted)) = item.get_mut("encrypted_content") else {
        return 0;
    };
    let Some(summary) = decode_compaction_summary(encrypted) else {
        return 0;
    };
    let (redacted, count) = r.filter.redact_cow(&summary, r.placeholders);
    if count > 0 {
        *encrypted = encode_compaction_summary(&redacted);
    }
    count
}

/// Gemini Content：`{ parts: [{ text } | { functionResponse }] }`。
/// 带 thought / thoughtSignature 的 part 不碰。
fn redact_gemini_content(r: &Redactor, content: &mut Value) -> usize {
    if is_model_message(content) {
        return 0;
    }
    let Some(Value::Array(parts)) = content.get_mut("parts") else {
        return 0;
    };
    parts
        .iter_mut()
        .map(|part| {
            let Some(obj) = part.as_object_mut() else {
                return 0;
            };
            let is_thought = obj.get("thought").and_then(Value::as_bool) == Some(true)
                || obj.contains_key("thoughtSignature")
                || obj.contains_key("thought_signature");
            if is_thought {
                return 0;
            }
            let text = obj.get_mut("text").map_or(0, |t| redact_string(r, t));
            if !r.tool_results {
                return text;
            }
            let response_key = if obj.contains_key("functionResponse") {
                "functionResponse"
            } else {
                "function_response"
            };
            text + obj
                .get_mut(response_key)
                .and_then(|f| f.get_mut("response"))
                .map_or(0, |v| redact_json_strings(r, v))
        })
        .sum()
}

/// `functionResponse.response` 是任意 JSON：逐个字符串叶子脱敏，键名不动。
/// 媒体在同级的 `functionResponse.parts` 里，不经过这里。
fn redact_json_strings(r: &Redactor, v: &mut Value) -> usize {
    match v {
        Value::String(_) => redact_string(r, v),
        Value::Array(items) => items.iter_mut().map(|i| redact_json_strings(r, i)).sum(),
        Value::Object(fields) => fields.values_mut().map(|f| redact_json_strings(r, f)).sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod magpie_plugin_span_tests;
#[cfg(test)]
mod tests;
