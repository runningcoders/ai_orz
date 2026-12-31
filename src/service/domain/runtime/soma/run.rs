//! Soma 的一次业务流程生命周期实例（数据）

use crate::pkg::RequestContext;
use crate::service::domain::runtime::soma::cancel::CancelToken;
use std::time::Instant;

/// 一次业务流程的生命周期实例
///
/// 不是 trait，而是随信号流经中枢与各组件的数据：`run_id` / `agent_id` / `scene`
/// 与请求上下文构成这次运行的稳定身份。组件实现按需读取，但不得改写它。
#[derive(Debug, Clone)]
pub struct SomaRun {
    /// 本次运行标识（默认由 `TimeId` 生成，可显式覆盖用于轨迹串联）
    pub run_id: String,
    /// 归属 Agent
    pub agent_id: String,
    /// 思考 / 反射场景标识（路由规则可按场景区分）
    pub scene: String,
    /// 请求上下文（日志链路 / 身份 / 存储门面）
    pub ctx: RequestContext,
    /// 本次运行开始时刻（组件计算耗时可读）
    pub started_at: Instant,
    /// 本 Run 归属的语音通话锚（`Some` = 本 Run 由语音段唤醒）
    ///
    /// 由 [`SomaSignal::voice_id`](super::signal::SomaSignal::voice_id) 在唤醒新 Run
    /// 时带入：语音 Run 与同 Agent 并行的消息 Run 互不混淆（同 Agent 通话期间完全
    /// 可能并行跑一条文字对话的 Run）。`None` = 非语音 Run，下行口不发声。
    pub voice_id: Option<String>,
    /// 本 Run 的取消令牌（中枢槽位与 Run 数据共用同一份）
    ///
    /// 效应器拿到的是 `&SomaRun`，凭它即可感知取消（barge-in 翻的就是这份令牌）；
    /// 不随 [`SomaRun::clone`] 复制出新令牌（`CancelToken` 内部是 `Arc`）。
    cancel: CancelToken,
}

impl SomaRun {
    /// 创建一次新的运行实例（自动生成 `run_id`）
    pub fn new(agent_id: impl Into<String>, scene: impl Into<String>, ctx: RequestContext) -> Self {
        Self {
            run_id: common::id::TimeId::generate().to_string(),
            agent_id: agent_id.into(),
            scene: scene.into(),
            ctx,
            started_at: Instant::now(),
            voice_id: None,
            cancel: CancelToken::new(),
        }
    }

    /// 指定 `run_id`（例如复用上游 trace / 路由 dedup 口径）
    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = run_id.into();
        self
    }

    /// 指定本 Run 归属的语音通话锚
    pub fn with_voice_id(mut self, voice_id: Option<String>) -> Self {
        self.voice_id = voice_id;
        self
    }

    /// 本 Run 的取消令牌（与中枢槽位共用；翻位即取消）
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// 已运行时长（毫秒）
    pub fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }
}
