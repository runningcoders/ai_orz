//! 反射链路的依赖倒置桥：pkg 只定义契约，domain 注入实现。
//!
//! ⚠️ 分层红线：pkg 不能依赖 service / dal / domain。旁路大脑要跑思考图
//! （domain）、产物重载要调 DAL，这些都只能由 domain 实现本 trait 后经
//! `ReflexHost::bind_*` 注入。宿主与 executor 只持有 trait object。

use async_trait::async_trait;
use std::fmt::Debug;

use super::decision::{ReflexDecision, ReflexTraceContext};
use super::signal::SensorSignal;
use super::stream::{GuidanceItem, SharedGuidanceStream};
use crate::models::reflex_artifact::{ReflexArtifact, ReflexArtifactScope, ReflexPollSpec};
use crate::pkg::RequestContext;

/// 产物仓储契约（domain 实现：按 agent 读锚点文件 + 变更时重载下游）
#[async_trait]
pub trait ReflexArtifactStore: Send + Sync + Debug {
    /// 读取指定 Agent 的产物。
    ///
    /// 读取/解析失败返回可读原因：宿主据此**保留上一版快照**，并在反射模式内
    /// 把原因作为内部指导发回 Agent，形成「改错 → 重注册」的闭环。
    ///
    /// `ctx` 提供归属用户 id：产物锚点在用户维度私有工作区
    /// `users/{uid}/agents/{aid}/work/reflex/`，不能只凭 agent_id 定位。
    async fn load(&self, ctx: &RequestContext, agent_id: &str) -> Result<ReflexArtifact, String>;

    /// 按任务上下文读取产物：任务产物是权威源，工作区只作编译前暂存。
    ///
    /// 默认回退到 [`Self::load`]（测试替身 / 未实现任务产物的仓储无需改签名）。
    async fn load_scoped(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        _scope: &ReflexArtifactScope,
    ) -> Result<ReflexArtifact, String> {
        self.load(ctx, agent_id).await
    }

    /// 产物变更后重载技能 / 协议 / 决策脚本。失败只告警，不阻断快通道。
    async fn on_changed(&self, ctx: &RequestContext, agent_id: &str, artifact: &ReflexArtifact);
}

/// 旁路大脑入口契约（domain 实现：复用思考图处理用户指导；产物由 Agent 经 FS /
/// 产物工具自己写入锚点并注册为任务产物）
#[async_trait]
pub trait ReflexBrainHook: Send + Sync + Debug {
    /// 异步跑一次旁路思考。实现内部跑思考图、每轮从 `stream` drain 实时指导注入，
    /// 调用方（worker）在它返回后再判断是否还有积压需要接力下一轮。
    ///
    /// `item` 是本次首条指导（已带消息的项目/任务上下文）；`stream` 是同一 Agent
    /// 的流式锚点，思考期间新到的消息由 `run_think` 在下一轮 LLM 前注入。
    async fn handle_guidance(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        item: &GuidanceItem,
        stream: &SharedGuidanceStream,
    );
}

/// 会话关闭语义：正常停机与异常中断必须分开写 trace。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReflexSessionClose {
    /// 用户退出 / Agent 删除 / AOP 停机：正常收尾。
    Stopped,
    /// tick task 意外终止：带宿主采集到的原因，trace 需标中断。
    Interrupted { reason: String },
}

impl ReflexSessionClose {
    /// 写进 `close_reason` 的稳定前缀（前端据此识别中断，不靠中文文案）。
    pub const INTERRUPTED_PREFIX: &'static str = "reflex_session_interrupted";

    pub fn is_interrupted(&self) -> bool {
        matches!(self, Self::Interrupted { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Stopped => None,
            Self::Interrupted { reason } => Some(reason),
        }
    }
}

/// 快通道决策契约（domain 实现：脚本解码并出招，必要时把小脑当子调用问一次）。
///
/// ⚠️ **framework ↔ script 是批量**：一拍里积压的实时刺激整批交给脚本，只调用一次
/// `decide`；返回的是动作列表（由游戏协议的 batch 声明决定一次提交或逐条单发）。
/// 指导类信号（user/agent/system）不进这里，走 `ReflexBrainHook` 的流式锚点。
///
/// ⚠️ 与 `ReflexBrainHook` 的关键差别：本方法**同步等待**结果（快通道本身就是
/// 人对游戏突发情况的反应时间）；脚本声明的 `timeout_ms` 到期就按兜底动作继续，
/// 绝不让 tick 挂着。
#[async_trait]
pub trait ReflexDecisionHook: Send + Sync + Debug {
    /// 对一批实时刺激裁决出**动作列表**；`None` = 没有可加载技能 / 决策不可用。
    ///
    /// `signals` 按到达顺序（旧→新），非空；脚本一次看完整批，不做逐帧回调。
    /// `trace` 由会话宿主给出（session_id + 会话内批次轮次），实现方据此把每次
    /// 决策写成同一条 trace 的一个 round；pkg 不依赖 trace 落盘模块。
    async fn decide(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signals: &[SensorSignal],
        trace: &ReflexTraceContext,
    ) -> Option<ReflexDecision>;

    /// 会话停止时关闭 trace run（默认 no-op，便于测试替身不实现）。
    ///
    /// 宿主只提供身份与停止语义，不写文件：落盘属于 domain 的 TraceSink 出口。
    /// 异常中断由监督者巡检发现后单独调用，原因经 `close` 透传。
    async fn on_session_stopped(
        &self,
        _ctx: &RequestContext,
        _agent_id: &str,
        _trace: &ReflexTraceContext,
        _close: ReflexSessionClose,
    ) {
    }
}

/// 主动拉取契约（domain 实现：按 tool_name 调平台工具读状态 → 包成 `SensorSignal`）。
///
/// ⚠️ 与决策 hook 的关键差别：拉取是**周期性探针**，不是对刺激的响应。产出的信号
/// 由 session 直接投进自己的有界 channel，跟消息直投的信号同构，决策脚本无感来源。
/// pkg 不碰工具 / 凭据 / DAL——这些全在 domain 实现里，遵守分层红线。
#[async_trait]
pub trait ReflexPollHook: Send + Sync + Debug {
    /// 拉取一次状态。
    ///
    /// `None` = 本次失败 / 无有效载荷（工具不存在、调用失败、pointer 未命中、
    /// 凭据缺失等），session 跳过这一拍，不产信号、不改会话状态。
    /// 失败留痕由实现方负责（sys_warn），高频下不刷日志由调用侧 ctx 的轻量档保证。
    async fn poll(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        spec: &ReflexPollSpec,
    ) -> Option<SensorSignal>;
}
