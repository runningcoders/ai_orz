//! 出站 HTTP 客户端预设
//!
//! 业务侧常用组合的命名入口：业务层只声明「要哪种客户端」，
//! 不再感知 `reqwest` 的具体配置细节。需要更细控制时用
//! [`HttpClientOptions`] 的 builder 方法叠加。

use super::client::{HttpClientOptions, MAX_TIMEOUT, MAX_TIMEOUT_MS, RedirectPolicy};
use common::error::{Error, Result};
use std::net::SocketAddr;
use std::time::Duration;

/// LLM 推理调用超时（毫秒）：120s
///
/// 推理响应普遍较慢（长上下文、工具调用循环），显著长于一般出站调用。
pub const LLM_TIMEOUT_MS: u64 = 120_000;
/// LLM 推理调用超时
pub const LLM_TIMEOUT: Duration = Duration::from_millis(LLM_TIMEOUT_MS);

/// LLM 流式调用的**空闲超时**：相邻 SSE chunk 的最大间隔（120s）
///
/// 流式模式下超时判定不再按请求总时长，而是按 chunk 间隔：只要**字节**持续到达
/// 即视为正常（含 content / reasoning 均空、只有 `tool_calls[].function.arguments`
/// 分片的 chunk），超过该阈值无任何新数据才判定流中断。
///
/// 取值与 [`LLM_TIMEOUT_MS`] 同档（120s），仍严格小于总时长硬上限
/// [`LLM_STREAM_TOTAL_TIMEOUT`]（600s）；2026-12 由 60s 上调，给首包延迟
/// （建连 + 排队 + TTFB + prefill）更宽的容忍档。
///
/// ⚠️ 这是空闲判定的**唯一**阈值（协议层 `consume_think_stream_with` 单点消费）：
/// 中枢层不再自设 idle 看门狗 —— 在别处再引这个常量做第二个计时器 = 重新引入
/// 2026-12「神经通路超时」双层看门狗回归。
pub const LLM_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// LLM 流式调用的**总时长硬上限**：防服务端异常（如无限心跳）导致请求永不结束
///
/// 取全局最大超时 [`MAX_TIMEOUT`]，由调用方逐请求覆盖客户端超时生效。
pub const LLM_STREAM_TOTAL_TIMEOUT: Duration = MAX_TIMEOUT;

/// 联邦出站调用超时（毫秒）：30s
pub const FEDERATION_TIMEOUT_MS: u64 = 30_000;
/// 联邦出站调用超时
pub const FEDERATION_TIMEOUT: Duration = Duration::from_millis(FEDERATION_TIMEOUT_MS);

/// 一般出站调用：管理面 / webhook / 三方 API（30s）
///
/// 适用于超时不敏感的一次性请求；默认值即为此预设。
pub fn outbound() -> HttpClientOptions {
    HttpClientOptions::new()
}

/// 模型出站是否绕过系统代理的环境开关（`true` / `false`，大小写不敏感）
///
/// **缺失或非法 ⇒ `false` ⇒ 行为不变**（仍走系统代理，与既有现网连通性一致）。
/// 设为 `true` 时模型出站客户端显式 `no_proxy()` —— 用于把
/// 「瞬时断流是不是系统代理引起的」这一假设变成**可验证**的开关，
/// 不是结论（没有证据表明代理是根因）。
pub const MODEL_NO_PROXY_ENV: &str = "AI_ORZ_MODEL_NO_PROXY";

/// 读 [`MODEL_NO_PROXY_ENV`]：`true` ⇒ 模型出站绕过系统代理；其余（含缺失）⇒ `false`
pub fn model_no_proxy_enabled() -> bool {
    std::env::var(MODEL_NO_PROXY_ENV)
        .map(|raw| raw.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// LLM 推理调用（120s）
pub fn llm() -> HttpClientOptions {
    HttpClientOptions::new().timeout(LLM_TIMEOUT)
}

/// 模型出站客户端选项：在 [`llm`] 之上按 `bypass_system_proxy` 显式选择代理口径
///
/// `false` ⇒ 与 [`llm`] 逐字段等价（**默认行为不变**）；
/// `true` ⇒ 显式 `no_proxy()`（绕过系统代理）。
/// `llm()` 自身的签名与行为**零改动**（`pkg/http/client.rs` 的默认值语义与
/// `#[cfg(test)]` 分支也不动）。
pub fn llm_with_proxy_policy(bypass_system_proxy: bool) -> HttpClientOptions {
    let opts = llm();
    if bypass_system_proxy {
        opts.no_proxy()
    } else {
        opts
    }
}

/// SSRF 防护出站：DNS pinning + 禁止重定向 + 禁用系统代理
///
/// 用于目标地址来自用户/工具配置的场景。三项缺一不可：
/// - **DNS pinning**：防 DNS rebinding（校验时与请求时解析到同一地址）
/// - **禁止重定向**：防 302 绕过地址校验跳转内网
/// - **禁用代理**：代理会绕过 DNS pinning
///
/// 确需走系统代理时用 [`HttpClientOptions::use_proxy`] 显式声明。
pub fn ssrf_guarded(
    host: impl Into<String>,
    pinned: Vec<SocketAddr>,
    timeout: Duration,
) -> HttpClientOptions {
    HttpClientOptions::new()
        .timeout(timeout)
        .no_proxy()
        .no_redirect()
        .resolve_to_addrs(host, pinned)
}

/// 按毫秒构造带校验的超时选项
///
/// 区间外（0 或 > [`MAX_TIMEOUT_MS`]）直接报错，用于配置驱动的超时必须显式合法的场景。
pub fn with_timeout_ms(timeout_ms: u64) -> Result<HttpClientOptions> {
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(Error::bad_request(format!(
            "invalid http timeout_ms: {timeout_ms} (must be 1..={MAX_TIMEOUT_MS})"
        )));
    }
    Ok(HttpClientOptions::new().timeout_ms(timeout_ms))
}

/// 构造指定超时：`None` 或零值回落 [`DEFAULT_TIMEOUT`]，超过 [`MAX_TIMEOUT`] 截断
pub fn with_timeout(timeout: Option<Duration>) -> HttpClientOptions {
    match timeout {
        Some(timeout) if timeout.as_nanos() > 0 => {
            HttpClientOptions::new().timeout(timeout.min(MAX_TIMEOUT))
        }
        _ => HttpClientOptions::new(),
    }
}

/// 重定向策略便捷构造：`max` 为 0 表示禁止重定向
pub fn redirect_policy(max: usize) -> RedirectPolicy {
    if max == 0 {
        RedirectPolicy::None
    } else {
        RedirectPolicy::Limited(max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkg::http::DEFAULT_TIMEOUT;

    #[test]
    fn llm_preset_is_longer_than_outbound() {
        assert!(llm().effective_timeout() > outbound().effective_timeout());
        assert_eq!(llm().effective_timeout(), LLM_TIMEOUT);
        assert_eq!(outbound().effective_timeout(), DEFAULT_TIMEOUT);
    }

    #[test]
    fn ssrf_preset_is_hardened() {
        let opts = ssrf_guarded("example.com", Vec::new(), Duration::from_secs(5));
        assert!(opts.no_proxy);
        assert_eq!(opts.redirect, RedirectPolicy::None);
        assert_eq!(opts.effective_timeout(), Duration::from_secs(5));
    }

    #[test]
    fn with_timeout_ms_rejects_out_of_range() {
        assert!(with_timeout_ms(0).is_err());
        assert!(with_timeout_ms(MAX_TIMEOUT_MS + 1).is_err());
        assert!(with_timeout_ms(1).is_ok());
    }

    #[test]
    fn llm_stream_timeouts_are_layered() {
        assert!(LLM_STREAM_IDLE_TIMEOUT < LLM_STREAM_TOTAL_TIMEOUT);
        assert_eq!(LLM_STREAM_TOTAL_TIMEOUT, MAX_TIMEOUT);
        // 阈值定档：空闲与推理调用超时同档（120s），总时长仍为 600s 硬上限
        assert_eq!(LLM_STREAM_IDLE_TIMEOUT, LLM_TIMEOUT);
        assert_eq!(LLM_STREAM_IDLE_TIMEOUT, Duration::from_secs(120));
        assert_eq!(LLM_STREAM_TOTAL_TIMEOUT, Duration::from_secs(600));
    }

    /// R8：开关默认关闭（行为不变）；`llm_with_proxy_policy(false)` 与 `llm()` 等价
    #[test]
    fn model_proxy_policy_defaults_to_system_proxy() {
        // 开关语义：仅当 env 显式为 true 才绕过；缺失/其它值 ⇒ false（行为不变）
        let expect = std::env::var(MODEL_NO_PROXY_ENV)
            .map(|v| v.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        assert_eq!(model_no_proxy_enabled(), expect);
        assert_eq!(MODEL_NO_PROXY_ENV, "AI_ORZ_MODEL_NO_PROXY");
        let off = llm_with_proxy_policy(false);
        assert!(!off.no_proxy, "false ⇒ 仍走系统代理");
        assert_eq!(off.effective_timeout(), llm().effective_timeout());
        let on = llm_with_proxy_policy(true);
        assert!(on.no_proxy, "true ⇒ 显式绕过系统代理");
        assert_eq!(on.effective_timeout(), llm().effective_timeout());
    }

    #[test]
    fn model_no_proxy_env_parses_truthy_only() {
        // 纯函数式断言：非法值/缺失都落到 false（用等价表达式钉语义）
        let parse = |raw: Option<&str>| {
            raw.map(|s| s.trim().eq_ignore_ascii_case("true"))
                .unwrap_or(false)
        };
        assert!(!parse(None));
        assert!(!parse(Some("1")));
        assert!(!parse(Some("yes")));
        assert!(!parse(Some("")));
        assert!(parse(Some("true")));
        assert!(parse(Some(" TRUE ")));
    }

    #[test]
    fn redirect_policy_zero_means_none() {
        assert_eq!(redirect_policy(0), RedirectPolicy::None);
        assert_eq!(redirect_policy(3), RedirectPolicy::Limited(3));
    }
}
