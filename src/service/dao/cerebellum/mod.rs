//! Cerebellum DAO - 小脑快判断（System One 决策模型 client）
//!
//! 与 `dao/cortex/native` 同构：无状态单例 + 全部配置从 `&ModelProviderPo` 读取。
//! jev（TypeSafe AI System One）不兼容 OpenAI 协议，走独立 System One client；
//! 协议编解码依据官方公开口径（70~500ms / $0.042 per 1M，未经真实端点实测，
//! 连通性 Spike 顺延至凭据到位后二期启动前集中纠偏）。
//!
//! 一期边界：超时缺省在此内建；**端点不再内建默认域名**，必须由 Provider 显式
//! 配置 `base_url`（不同付费渠道/代理网关域名不同，无法安全推断）。「默认小脑」
//! 的获取由 `dao::model_provider::get_default_cerebellum_provider` 承担（status
//! 单启用即默认标记，多小脑模型可配置、随时切换零额外操作）；Brain 注入 /
//! 运行时选路归二期（B2/B3），本模块一期无运行时消费点。

pub mod client;

use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use async_trait::async_trait;
use common::api::cerebellum::{CerebellumQuestion, ThinkFastResult};
use common::error::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

/// 默认请求超时（毫秒）：小脑快判断的全局缺省预算；config.timeout_ms 可逐模型覆盖
///
/// **终态 = 5000ms**（AMan 2026-12-07 指令「不要了，调成 5 秒吧，这里 5 秒我们也能接受，
/// 统一都调到 5 秒」）。沿革：`800 → 1000（cedf4022）→（误）800（ea06affb）→ 1000
/// → 3000（AMan 01a1c5c9「先试试」）→ 5000（本轮统一）`。此前 `01a1c5af` 的「统一 5 秒」
/// 曾被 `01a1c5c9` 撤回，本轮用户重新裁定统一 5 秒，即以本条为准。
///
/// 本常量是整批共享的**一份**预算（`BrainDal::decide` 的 for 循环整体包一个
/// `tokio::time::timeout`），作用于全部已接 scene；其中 `entry_gate` 是**每条入站消息**
/// 都过的门 —— 端点挂掉时每条消息都要白等到超时，统一 5 秒意味着最坏白等上限也是 5 秒。
/// 风险兜底不靠这个数字，靠既有熔断与降级语义：
/// - `chain_reply` 有 `CEREBELLUM_FAILURE_THRESHOLD = 3` / `PROBE_EVERY = 5` 的串行熔断
///   （连续 3 次失败开闸、之后每 5 次探一次），开闸期间 `degraded=circuit_open`、零调用零等待；
/// - 其余 scene 失败一律降级走原逻辑（`DecisionOutcome.degraded`），不阻断主流程。
///
/// **回退方式**：把本常量改回 `1_000` 即回退（单点，无第二处派生数字；`chain_reply`
/// 的场景级声明 `SCENE_TIMEOUT_MS = 5000` 与本值相同，不再承担「比缺省更高」的语义）。
///
/// 取值顺序（三级链，唯一梯子点是 `brain::effective_timeout_ms`）：
/// `DecisionRequest.timeout_ms`（场景声明）→ `provider.config.timeout_ms` → 本常量。
pub const DEFAULT_CEREBELLUM_TIMEOUT_MS: u64 = 5_000;

/// Cerebellum DAO trait - 小脑快判断接口
#[async_trait]
pub trait CerebellumDao: Send + Sync {
    /// 快判断：单次请求并行评估多个类型化问题（noul/choice/score）
    ///
    /// 请求 model 取 `provider.model_name`（默认小脑模型标识不内建，
    /// 由 model_providers 记录本身承载）。
    async fn think_fast(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        state: Value,
        questions: BTreeMap<String, CerebellumQuestion>,
    ) -> Result<ThinkFastResult>;
}

/// System One client 单例
pub struct SystemOneCerebellumDao {
    client: reqwest::Client,
}

impl SystemOneCerebellumDao {
    fn new() -> Self {
        let client = crate::pkg::http::presets::llm()
            .build()
            .expect("Failed to build reqwest client for SystemOneCerebellumDao");
        Self { client }
    }
}

#[async_trait]
impl CerebellumDao for SystemOneCerebellumDao {
    async fn think_fast(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        state: Value,
        questions: BTreeMap<String, CerebellumQuestion>,
    ) -> Result<ThinkFastResult> {
        client::think_fast(&ctx, &self.client, provider, state, questions).await
    }
}

// ==================== 单例管理 ====================

static CEREBELLUM_DAO: OnceLock<Arc<dyn CerebellumDao>> = OnceLock::new();

/// 获取 Cerebellum DAO 单例
pub fn dao() -> Arc<dyn CerebellumDao> {
    CEREBELLUM_DAO
        .get()
        .cloned()
        .expect("CerebellumDao not initialized, call cerebellum::init() first")
}

/// 获取 Cerebellum DAO 单例（未初始化返回 `None`，不 panic）
///
/// ⚠️ **生产调用点（小脑快判断路由）必须用它，不能用 [`dao`]** —— 小脑是
/// **可选增强**（B3 快判断路由，命中与否都只是优化），不是主流程的依赖项。
/// 单例未初始化时正确行为是**降级跳过**，而不是 panic 掉整个思考循环：
/// 小脑一挂就把主模型的完整思考一起拖垮，是典型的「增强功能反向劫持主流程」。
pub fn try_dao() -> Option<Arc<dyn CerebellumDao>> {
    CEREBELLUM_DAO.get().cloned()
}

/// 初始化 Cerebellum DAO 单例
pub fn init() {
    let _ = CEREBELLUM_DAO.set(Arc::new(SystemOneCerebellumDao::new()));
}
