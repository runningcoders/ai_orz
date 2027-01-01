//! Cerebellum DAO - 小脑快判断（System One 决策模型 client）
//!
//! 与 `dao/cortex/native` 同构：无状态单例 + 全部配置从 `&ModelProviderPo` 读取。
//! jev（TypeSafe AI System One）不兼容 OpenAI 协议，走独立 System One client；
//! 协议编解码依据官方公开口径（70~500ms / $0.042 per 1M，未经真实端点实测，
//! 连通性 Spike 顺延至凭据到位后二期启动前集中纠偏）。
//!
//! **契约边界（本模块的存在理由）**：上层（DAL / Domain）只说「问什么」
//! （[`DecisionRequest`]：题型 + 上下文）与「拿到什么」（[`DecisionAnswers`]），
//! 一个 wire DTO 都不接触。三处协议差异全部在这里消化：
//! 1. 题型映射（`Pick`/`Grade`/`Presence` → `choice`/`score`/`noul` 的 `type` + `criteria`）；
//! 2. 答案映射（协议三型 → [`DecisionValue`]）；
//! 3. 视觉降级（provider 未开 `supports_vision` 时剥掉 state 里的 `image_url` part）。
//!
//! 这样 pkg 侧换实现（换厂商、换报文版本、换答案形态）只会改到本文件，
//! 上层调用点零改动——这正是分层解耦要买到的东西。
//!
//! 一期边界：超时缺省在此内建；**端点不再内建默认域名**，必须由 Provider 显式
//! 配置 `base_url`（不同付费渠道/代理网关域名不同，无法安全推断）。「默认小脑」
//! 的获取由 `dao::model_provider::get_default_cerebellum_provider` 承担（status
//! 单启用即默认标记，多小脑模型可配置、随时切换零额外操作）；Brain 注入 /
//! 运行时选路归二期（B2/B3）。

use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::policy::{DecisionAnswers, DecisionRequest, DecisionValue, QuestionSpec};
use async_trait::async_trait;
use common::api::cerebellum::{
    CerebellumAnswer, CerebellumQuestion, CerebellumUsage, QuestionCriteria, QuestionType,
};
use common::error::{Result, err};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

/// 默认请求超时（毫秒）：判别值唯一，定义已下沉 `pkg::provider::DEFAULT_CEREBELLUM_TIMEOUT_MS`。
pub use crate::pkg::provider::DEFAULT_CEREBELLUM_TIMEOUT_MS;

/// 一次决策调用的**业务**结果：结论 + 计量
///
/// 关键是 `answers` 的类型：协议侧的 `answers` 是 `qid → CerebellumAnswer`
/// （三型枚举 + 协议字段名），**只在本模块内出现**。上层拿到的永远是
/// [`DecisionAnswers`]（`qid → DecisionValue`），换厂商 / 换报文版本不用改上层。
#[derive(Debug, Clone, Default)]
pub struct DecisionCallResult {
    /// 各题结论；缺失的题不会出现在表里
    pub answers: DecisionAnswers,
    /// token 计量（协议侧的 usage 已在本层归一成这两项）
    pub usage: CerebellumUsage,
}

/// Cerebellum DAO trait - 小脑快判断接口
#[async_trait]
pub trait CerebellumDao: Send + Sync {
    /// 快判断：单次请求并行评估多个类型化问题（noul/choice/score）
    ///
    /// 请求 model 取 `provider.model_name`（默认小脑模型标识不内建，
    /// 由 model_providers 记录本身承载）。`request.scene` 只用于观测与日志。
    ///
    /// `timeout_ms` 由调用方在 `request` 被消费前从 `DecisionRequest.timeout_ms` 取出，
    /// 单列传入协议层，保证 HTTP 超时与 DAL 的外层整批超时用同一场景口径。
    async fn decide(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        request: DecisionRequest,
        timeout_ms: Option<u64>,
    ) -> Result<DecisionCallResult>;
}

/// 决策能力 DAO 实现（按 `provider.provider_type` 分发到对应协议实现）
///
/// 名字沿用一期叫法：当时只有 System One 一族（Jev 与百炼 Qwen 都打 `/systemone`）。
/// 接入其它决策协议时**不要**在本类型里加分支——加一行
/// [`crate::pkg::provider::decision_provider`] 的分发表即可，本文件不用改。
pub struct SystemOneCerebellumDao {
    client: reqwest::Client,
}

impl SystemOneCerebellumDao {
    fn new() -> Self {
        let bypass_system_proxy = crate::pkg::http::presets::model_no_proxy_enabled();
        let client = crate::pkg::http::presets::llm_with_proxy_policy(bypass_system_proxy)
            .build()
            .expect("Failed to build reqwest client for SystemOneCerebellumDao");
        crate::log_info!(
            "模型出站客户端已构建: kind=cerebellum bypass_system_proxy={} env={}",
            bypass_system_proxy,
            crate::pkg::http::presets::MODEL_NO_PROXY_ENV
        );
        Self { client }
    }
}

#[async_trait]
impl CerebellumDao for SystemOneCerebellumDao {
    async fn decide(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        request: DecisionRequest,
        timeout_ms: Option<u64>,
    ) -> Result<DecisionCallResult> {
        let scene = request.scene;
        let (state, questions) = to_wire_request(request);

        // 视觉能力位是 **provider 配置 × 报文形态** 的交点，只有本层同时知道两者：
        // state 可能是 content parts 数组（含 `image_url`），不支持视觉时必须剥掉
        // 并留占位；DAL 不该知道「state 是数组还是对象、图片 part 长什么样」。
        let state = if provider.config().supports_vision_or_default() {
            state
        } else {
            let (state, dropped) = strip_image_parts(state);
            if dropped > 0 {
                log_warn!(
                    ctx,
                    "cerebellum_decide",
                    scene = scene,
                    dropped_images = dropped,
                    "decision provider has no vision, image parts dropped: provider_id={}",
                    provider.id
                );
            }
            state
        };

        // 协议选择下沉到 pkg::provider：由 DecisionProvider trait 的 impl 决定 wire 协议
        // （Jev / Qwen = System One `/systemone`）。DAO 只做分发，不写死任何 client。
        let protocol =
            crate::pkg::provider::decision_provider(provider.provider_type).ok_or_else(|| {
                err!(
                    UnsupportedOperation,
                    "provider type {} has no decision protocol implementation",
                    provider.provider_type
                )
            })?;
        let result = protocol
            .decide(ctx, &self.client, provider, state, questions, timeout_ms)
            .await?;

        let mut answers = DecisionAnswers::new();
        for (qid, answer) in result.answers {
            answers = answers.with(qid, to_decision_value(&answer));
        }
        Ok(DecisionCallResult {
            answers,
            usage: result.usage,
        })
    }
}

/// provider **显式**配置的请求超时（毫秒）；未配置 / 脏 config 一律 `None`
///
/// 只取值、不告警：脏 config 在真正发请求时由协议层留痕（`systemone` 的
/// `resolve_timeout_ms`），这里再报一次就是同一件事两条日志。
/// 与协议层读的是同一个 `ModelProviderConfig::timeout_ms`（`try_config` 单一入口）。
pub fn provider_timeout_ms(provider: &ModelProviderPo) -> Option<u64> {
    provider.try_config().ok().and_then(|cfg| cfg.timeout_ms)
}

// ==================== 请求映射（业务契约 → wire DTO） ====================

/// `DecisionRequest` → `(state, 协议题表)`
///
/// Pick / Grade / Presence 与 choice / score / noul 一一对应。
/// 这里唯一需要「翻译」的地方就是题型映射——策略只需声明语义，协议细节留在本层。
///
/// `pub(crate)`：仅为了让契约测试能对这组映射做断言
/// （`Presence` 误带 criteria 会让**整批**请求 400，是本层最典型的静默雷）。
pub(crate) fn to_wire_request(
    req: DecisionRequest,
) -> (Value, BTreeMap<String, CerebellumQuestion>) {
    let questions = req
        .questions
        .into_iter()
        .map(|(qid, spec)| {
            let question = match spec {
                QuestionSpec::Pick {
                    instructions,
                    options,
                } => CerebellumQuestion {
                    question_type: QuestionType::Choice,
                    instructions,
                    criteria: Some(QuestionCriteria::Choices(options)),
                },
                QuestionSpec::Grade {
                    instructions,
                    levels,
                } => CerebellumQuestion {
                    question_type: QuestionType::Score,
                    instructions,
                    criteria: Some(QuestionCriteria::Levels(levels)),
                },
                QuestionSpec::Presence { instructions } => CerebellumQuestion {
                    question_type: QuestionType::Noul,
                    instructions,
                    criteria: None,
                },
            };
            (qid, question)
        })
        .collect();
    (req.state, questions)
}

/// 协议答案 → 引擎结论：三型无损、置信度不丢
pub(crate) fn to_decision_value(answer: &CerebellumAnswer) -> DecisionValue {
    match answer {
        CerebellumAnswer::Choice {
            choice,
            confidence,
            probabilities,
        } => DecisionValue::Pick {
            chosen: choice.clone(),
            confidence: *confidence,
            weights: probabilities.clone(),
        },
        CerebellumAnswer::Score {
            score, confidence, ..
        } => DecisionValue::Grade {
            score: *score,
            confidence: *confidence,
        },
        CerebellumAnswer::Noul { noul } => DecisionValue::Presence { value: *noul },
    }
}

// ==================== 视觉降级（报文形态） ====================

/// 决策模型不支持视觉时的协议降级：从 content parts 中剔除图像 part，
/// 并在首个 text part 尾部标注未展示张数（与 Cortex no-vision 降级同口径）。
///
/// 只处理数组形态（OpenAI vision content parts）；对象 / 字符串 state 原样返回，
/// 其它场景的纯文本决策输入不受影响。返回 `(降级后的 state, 丢弃的图片数)`。
pub(crate) fn strip_image_parts(state: Value) -> (Value, usize) {
    let Value::Array(parts) = state else {
        return (state, 0);
    };
    let mut kept = Vec::with_capacity(parts.len());
    let mut dropped = 0usize;
    for part in parts {
        if part.get("type").and_then(Value::as_str) == Some("image_url") {
            dropped += 1;
        } else {
            kept.push(part);
        }
    }
    if dropped == 0 {
        return (Value::Array(kept), 0);
    }
    let note = crate::pkg::adapter::vision::omitted_images_note(dropped, "当前决策模型");
    // 极端情况下状态只有图片没有文本：整段降级为一句占位，避免下发空数组。
    if kept.is_empty() {
        return (Value::String(note), dropped);
    }
    if let Some(part) = kept
        .iter_mut()
        .find(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        && let Some(text) = part.get("text").and_then(Value::as_str)
    {
        let text = format!("{text}{note}");
        part["text"] = Value::String(text);
    }
    (Value::Array(kept), dropped)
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

#[cfg(test)]
mod tests;
