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

use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use async_trait::async_trait;
use common::api::cerebellum::{CerebellumQuestion, ThinkFastResult};
use common::error::{Result, err};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

/// 默认请求超时（毫秒）：判别值唯一，定义已下沉 `pkg::provider::DEFAULT_CEREBELLUM_TIMEOUT_MS`。
pub use crate::pkg::provider::DEFAULT_CEREBELLUM_TIMEOUT_MS;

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
        // 协议选择下沉到 pkg::provider：由 DecisionProvider trait 的 impl 决定 wire 协议
        // （Jev = System One `/systemone`）。DAO 只做分发，不再无条件写死 SystemOne client。
        let protocol =
            crate::pkg::provider::decision_provider(provider.provider_type).ok_or_else(|| {
                err!(
                    UnsupportedOperation,
                    "provider type {} has no decision protocol implementation",
                    provider.provider_type
                )
            })?;
        protocol
            .decide(ctx, &self.client, provider, state, questions)
            .await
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
