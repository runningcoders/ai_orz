//! Runtime Awakening 具体实现
//!
//! 本文件只保留 `RuntimeAwakening` trait 的四大入口方法：
//! - `wake_agent_brain`：装配 Brain
//! - `awaken`：唤醒并跑完一次思考生命周期（**编排在 `lifecycle::standard`，
//!   图执行仍走 `legacy_awaken`**；这里只做入口转发，见方法注释）
//! - `settle_pending`：沉睡沉淀记忆（**编排在 `lifecycle::settle`，图执行走
//!   `legacy_settle`**）
//! - `analyze_input_intent`：意图分析（**编排在 `lifecycle::intent`**，核心委托
//!   `intent_analyze`）
//!
//! 共享类型在 `types.rs`，think loop 引擎在 `think_loop.rs`，
//! 意图分析核心 + JSON 解析在 `intent_analyze.rs`，总结退出在 `summary.rs`。

use crate::enrich_ctx;
use crate::models::agent::Agent;
use crate::models::cortex_types::{ImagePart, ToolDescriptor};
use crate::models::memory::{Memory, MemoryIndexPlan};
use crate::models::message::Message;
use crate::models::prompt_builder::{PriorMessageScope, PromptBuilder};
use crate::models::skill::SkillPo;
use crate::pkg::agent_runtime_state::{AgentRuntimeStateManager, AgentThinkRuntime};
use crate::pkg::paths;
use crate::pkg::request_context::RequestContext;
use crate::service::dao::memory::{MemoryQuery, MemorySortOrder};
use crate::service::domain::runtime::{
    AwakeningResult, RuntimeAwakening, RuntimeDomain, RuntimeDomainImpl,
};
use common::enums::ThinkingScene;
use common::enums::{MemoryStatus, MemoryType};
use common::error::Result;
use std::sync::Arc;

use super::think_loop::{context_overflow_threshold, memory_index_budget_for};

/// 单条多模态用户消息的视觉 part 上限（锚点 + 本批注入消息共用）
///
/// 单一事实源在 `common::mime::MAX_VISION_IMAGES`；此别名只为保留既有引用路径。
pub(crate) const MAX_IMAGES_PER_MESSAGE: usize = common::mime::MAX_VISION_IMAGES;

// ==================== re-export（保持外部引用路径不变）====================
// pub use 同时完成导入（供本文件内部使用）和 re-export（供外部 awakening::xxx 访问）

pub use super::intent_analyze::{extract_first_json_object, parse_intent_analysis_json};
pub use super::types::{IntentAnalysis, ThinkLoopResult, ThinkingOptions};

// ==================== 场景辅助函数（消除重复逻辑）====================

/// 创建思考运行时并注册到 StateManager。
///
/// 在 awaken / sleep_and_settle / intent_analyze / summary 中重复出现的初始化逻辑：
/// 1. 创建 AgentThinkRuntime（绑定 trace_id）
/// 2. 注册到 AgentRuntimeStateManager（供 cancel-thinking / runtime-status 查询）
/// 3. 把上下文压缩阈值同步进运行时内存（纯内存不入库），供前端渲染进度
///
/// 退出裁决脚本不在这里构造：`run_think_loop` 会按名从策略配置中心装载。
pub(super) fn init_think_runtime(agent: &Agent, trace_id: &str) -> Arc<AgentThinkRuntime> {
    let think_runtime = Arc::new(AgentThinkRuntime::new(
        agent.po.id.clone(),
        trace_id.to_string(),
    ));
    AgentRuntimeStateManager::global().set_think_runtime(&agent.po.id, think_runtime.clone());
    let overflow_threshold = context_overflow_threshold(agent).unwrap_or(0);
    AgentRuntimeStateManager::global()
        .record_context_length_threshold(&agent.po.id, overflow_threshold);
    think_runtime
}

/// 按场景过滤工具，构建 ToolDescriptor 列表
///
/// sleep_and_settle / intent_analyze / summary / awaken 共用的工具过滤逻辑。
/// awaken 场景**绑定即权限**，绑定到该 Agent 的工具全量注入（见
/// `ThinkingScene::is_tool_allowed`）；其余内部循环场景仍按 tag 白名单收敛，
/// 作为无人值守时的安全护栏。
pub(super) fn build_scene_tool_descriptors(
    agent: &Agent,
    scene: ThinkingScene,
) -> Vec<ToolDescriptor> {
    agent
        .tools()
        .iter()
        .filter(|t| scene.is_tool_allowed(&t.po.get_tags()))
        .map(ToolDescriptor::from)
        .collect()
}

/// 按场景过滤技能，返回 SkillPo 列表
///
/// sleep_and_settle / intent_analyze / summary 中重复出现的技能过滤逻辑。
/// awaken 场景不过滤技能（全量加载），不调用此函数。
/// 沉淀场景的「近期已沉淀记忆」参考条数
///
/// 只取少量：主要价值是衔接上次沉淀被预算截断的情况，让 Agent 看到「上一段沉淀到哪了」。
/// 完整上下文由 Agent 用 `search_memory` 按需检索，不在这里铺开。
const SETTLED_REFERENCE_LIMIT: usize = 5;

/// 压缩后下一轮补充的「更早的记忆」条数
///
/// 只给少量：主体上下文是【上一轮工作压缩结果】，这里仅作连续性线索，
/// 多给会挤占预算。完整历史由 Agent 用 `search_memory` 按需检索。
const PAST_MEMORIES_LIMIT: usize = 5;

impl RuntimeDomainImpl {
    /// 查询最近若干条短期记忆摘要，作为压缩后下一轮的「更早的记忆」参考
    ///
    /// `exclude_id` 为本次压缩刚落库那条记忆的 id —— 它的内容已经在
    /// 【上一轮工作压缩结果】里，必须排除，否则同一份内容出现两次。
    ///
    /// 查询失败不阻断：参考块是锦上添花，缺了也能正常工作。
    // `pub(crate)`：`legacy_awaken` 编排的 MemoryProvider 复用同一查询口径
    // （压缩后的「更早的记忆」参考块），不能各自再写一份。
    pub(crate) async fn query_past_memories(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        exclude_id: Option<&str>,
    ) -> Vec<String> {
        // 多取一条：被排除的那条大概率是最新的一条，多取一条才能凑够 PAST_MEMORIES_LIMIT
        let result = self
            .memory()
            .query(
                ctx.clone(),
                MemoryQuery {
                    agent_id: Some(agent_id.to_string()),
                    memory_type: Some(MemoryType::ShortTerm),
                    limit: Some(PAST_MEMORIES_LIMIT + 1),
                    order: MemorySortOrder::RecentFirst,
                    ..Default::default()
                },
            )
            .await;

        match result {
            Ok(memories) => memories
                .iter()
                .filter(|m| match (&m.po, exclude_id) {
                    (crate::models::memory::MemoryPo::ShortTerm(st), Some(id)) => st.id != id,
                    _ => true,
                })
                .filter_map(|m| m.to_prompt_summary())
                .take(PAST_MEMORIES_LIMIT)
                .collect(),
            Err(e) => {
                log_warn!(
                    &ctx,
                    "awaken",
                    error = ?e,
                    "查询更早记忆失败，跳过参考区块"
                );
                Vec::new()
            }
        }
    }

    /// 查询最近若干条**已沉淀**短期记忆的摘要，作为沉淀 prompt 的参考线索
    ///
    /// 与 `get_recent_context` 的区别：
    /// - 只取 `status = Settled` 的（已整合进图谱，不是待处理对象）
    /// - 只取 5 条（历史对话索引块按字符预算加载，条数不固定），避免与
    ///   【待沉淀的短期记忆】重复占用预算
    ///
    /// 查询失败不阻断沉淀流程——参考块是锦上添花，缺了也能正常工作。
    pub(crate) async fn query_settled_reference(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Vec<String> {
        let result = self
            .memory()
            .query(
                ctx.clone(),
                MemoryQuery {
                    agent_id: Some(agent_id.to_string()),
                    status: Some(MemoryStatus::Settled),
                    memory_type: Some(MemoryType::ShortTerm),
                    limit: Some(SETTLED_REFERENCE_LIMIT),
                    order: MemorySortOrder::RecentFirst,
                    ..Default::default()
                },
            )
            .await;

        match result {
            Ok(memories) => memories
                .iter()
                .filter_map(|m| m.to_prompt_summary())
                .collect(),
            Err(e) => {
                log_warn!(
                    &ctx,
                    "sleep_and_settle",
                    error = ?e,
                    "查询近期已沉淀记忆失败，跳过参考区块"
                );
                Vec::new()
            }
        }
    }
}

/// 本体词表注入（design §5.4）：awaken / settle / intent_analyze 三场景共用挂载
///
/// 优雅降级：本体子系统未初始化（`try_dal` 为 `None`）或词表查询失败时跳过注入，
/// 可选增强不阻断唤醒主流程；词表为空时 builder 渲染空区块，同样无感。
pub(super) async fn mount_ontology_lexicon(
    ctx: &RequestContext,
    builder: &mut dyn crate::models::prompt_builder::PromptBuilder,
) {
    let Some(ontology) = crate::service::dal::ontology::try_dal() else {
        return;
    };
    match ontology.load_lexicon_summary(ctx.clone()).await {
        Ok(summary) => builder.ontology_lexicon(&summary),
        Err(e) => log_warn!(ctx, "awaken", "加载本体词表失败，跳过词表注入: {:?}", e),
    }
}

/// 当前消息资源预解析（批4 §2.5：文本详情 + vision parts 双产出，一次 DAL 查询）
///
/// 仅处理 `from_role=User` 的当前消息（历史消息零注入 = token 裁剪口径）：
/// - 旁路文件消息：`content=attachment id` + `file_meta`（delivery.rs 落库口径）；
/// - Text/Mixed 协议引用：`[文本](attachment:id)` / `[文本](artifact:id)`（extract_refs）。
///
/// 内置上限：单图 ≤10MB、单条 ≤4 张、mime 白名单为视觉模型支持集
/// （png/jpeg/gif/webp，统一取 `common::mime`）；
/// 超限或非图片 → 降级为文本占位行（不中断）；查询失败 → log_warn 跳过
/// （优雅降级，与 mount_ontology_lexicon 同构：可选增强不阻断唤醒主流程）。
///
/// 返回：(资源上下文文本详情行, 当前消息图像 parts)
/// 锚点 + 本批吸收消息的附件统一解析
///
/// 注入消息只带附件引用（`InjectedMessage::attachment_ids`），不携带 base64；
/// 视觉 part 在这里一次性解析，共用同一张 4 张上限的白名单。返回的第三项是
/// 「仅注入消息贡献的图像」，供 Phase 2 seed / 续跑追加去重合并（Phase 1 修订
/// 可能已经把它们放进同一条多模态消息，重复追加会撑爆上限）。
async fn resolve_message_resources(
    ctx: &RequestContext,
    message: &Message,
    extra_attachment_ids: &[String],
) -> (Vec<String>, Vec<ImagePart>, Vec<ImagePart>) {
    let mut lines: Vec<String> = Vec::new();
    let mut images: Vec<ImagePart> = Vec::new();

    // 仅用户发来的当前消息注入（token 裁剪口径：历史/系统消息零图像 part）
    if message.from_role() != common::enums::MessageRole::User {
        return (lines, images, Vec::new());
    }

    let att_ids = message.attachment_ref_ids();
    let (_, ref_arts) = message.resource_ref_ids();
    if att_ids.is_empty() && ref_arts.is_empty() && extra_attachment_ids.is_empty() {
        return (lines, images, Vec::new());
    }

    let artifact_dal = crate::service::dal::artifact::dal();
    for att_id in &att_ids {
        append_attachment_resource(ctx, att_id, "附件", &mut images, &mut lines).await;
    }
    let injected_from = images.len();
    // 与锚点引用去重：同一附件既被锚点引用又被补充消息引用时只注入一次。
    let mut seen: std::collections::HashSet<String> = att_ids.iter().cloned().collect();
    for att_id in extra_attachment_ids {
        if !seen.insert(att_id.clone()) {
            continue;
        }
        append_attachment_resource(ctx, att_id, "补充输入附件", &mut images, &mut lines).await;
    }
    let injected_images = images[injected_from..].to_vec();

    for art_id in &ref_arts {
        match artifact_dal.find_by_id(ctx.clone(), art_id).await {
            Ok(Some(art)) => {
                let po = &art.po;
                let desc = prompt_excerpt(&po.description, 64);
                lines.push(format!(
                    "产物「{}」 · {} · {desc}",
                    po.name, po.file_meta.0.mime_type
                ));
            }
            Ok(None) => {
                lines.push(format!("产物「{art_id}」：未找到（可能已删除）"));
            }
            Err(e) => {
                log_warn!(ctx, "awaken", "预解析产物 {art_id} 查询失败，跳过: {e:?}");
            }
        }
    }

    (lines, images, injected_images)
}

/// 把一组附件引用解析成视觉 part（供轮级 `poll_round` 尾插带图补充消息用）。
///
/// 与锚点 / 补充输入共用 [`append_attachment_resource`]，4 张 / 10MB /
/// `image/*` 白名单口径完全一致；同 ID 去重，超限项只留文本占位行。
/// 轮级图无法访问 `PrepareNode` 的 messages，故在此把图片直接装进尾插的
/// 那一条 `UserMultimodal`，避免图片只留在 `absorbed_attachment_ids` 里
/// 却因没有 PrepareNode 重跑而永远不进模型请求。
///
/// 返回 `(视觉 parts, 资源行)`：资源行描述每个附件（名称 / id / mime / 大小，
/// 以及未通过视觉准入的原因），调用方必须把它们并入尾插文本 —— 否则 PDF、
/// 文本等非图片附件会在轮级注入时静默消失，模型只看到图片看不到文件说明。
pub(crate) async fn resolve_injected_images(
    ctx: &RequestContext,
    attachment_ids: &[String],
) -> (Vec<ImagePart>, Vec<String>) {
    let mut images = Vec::new();
    let mut lines = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for att_id in attachment_ids {
        if seen.insert(att_id.clone()) {
            append_attachment_resource(ctx, att_id, "补充输入附件", &mut images, &mut lines).await;
        }
    }
    (images, lines)
}

/// 单条附件的资源行 + 视觉 part 解析（超限只留文本占位行，不中断）
async fn append_attachment_resource(
    ctx: &RequestContext,
    att_id: &str,
    label: &str,
    images: &mut Vec<ImagePart>,
    lines: &mut Vec<String>,
) {
    use base64::Engine as _;
    let attachment_dal = crate::service::dal::attachment::dal();
    let att = match attachment_dal.get_by_id(ctx.clone(), att_id).await {
        Ok(Some(att)) => att,
        Ok(None) => {
            lines.push(format!("{label}「{att_id}」：未找到（可能已删除）"));
            return;
        }
        Err(e) => {
            log_warn!(ctx, "awaken", "预解析附件 {att_id} 查询失败，跳过: {e:?}");
            return;
        }
    };
    let po = &att.po;
    // 生效 MIME（泛型按文件名补齐）：校验视觉白名单并归一成规范类型，
    // 历史 octet-stream / image/jpg 靠这里自愈，不必重传。
    let mime = po.effective_mime_type();
    let size = po.size;
    lines.push(attachment_resource_line_with_label(po, att_id, label));
    let vision_mime = match image_part_admission(&mime, size, images.len()) {
        Ok(canonical) => canonical,
        Err(reason) => {
            lines.push(format!("  （{reason}）"));
            return;
        }
    };
    match attachment_dal.read_file(&att) {
        Ok(bytes) => images.push(ImagePart {
            mime_type: vision_mime.to_string(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        }),
        Err(e) => {
            log_warn!(
                ctx,
                "awaken",
                "预解析附件 {att_id} 读取失败，仅保留文本详情: {e:?}"
            );
            lines.push("  （附件读取失败，未注入视觉输入）".to_string());
        }
    }
}

/// 附件资源行：名称 + id + mime + 大小；已写入摘要时附带截断预览，
/// 让模型能直接判断是否需要重新识别/覆盖，无需额外查询。
#[cfg(test)]
fn attachment_resource_line(po: &crate::models::attachment::AttachmentPo, att_id: &str) -> String {
    attachment_resource_line_with_label(po, att_id, "附件")
}

/// 带来源标签的资源行：锚点附件写「附件」，补充消息附件写「补充输入附件」
fn attachment_resource_line_with_label(
    po: &crate::models::attachment::AttachmentPo,
    att_id: &str,
    label: &str,
) -> String {
    let mut line = format!(
        "{label}「{}」 (id: {att_id}) · {} · {} 字节",
        po.original_name,
        po.effective_mime_type(),
        po.size
    );
    let description = po.description.trim();
    if !description.is_empty() {
        line.push_str(&format!(" · 摘要：{}", prompt_excerpt(description, 64)));
    }
    line
}

/// 资源行摘录：trim 后超长截断并加省略号（附件与产物行统一口径）
fn prompt_excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() > max_chars {
        format!("{}…", trimmed.chars().take(max_chars).collect::<String>())
    } else {
        trimmed.to_string()
    }
}

/// 图像准入校验（纯函数，供单测）：视觉白名单 + 单图 ≤10MB + 单条 ≤4 张；
/// 超限返回占位说明（降级文本，不中断）。
///
/// 命中时返回**归一后的规范 MIME**（`image/jpg` → `image/jpeg`），调用方必须用它
/// 构造视觉 part；白名单与上限统一取 `common::mime`，与反射快通道同一事实源。
fn image_part_admission(
    mime: &str,
    size: i64,
    current_images: usize,
) -> std::result::Result<&'static str, String> {
    let Some(vision_mime) = common::mime::vision_image_mime(mime) else {
        return Err(format!(
            "mime「{mime}」不在视觉模型支持的图像格式白名单（png/jpeg/gif/webp），未注入视觉输入"
        ));
    };
    if size > common::mime::MAX_VISION_IMAGE_BYTES {
        return Err(format!(
            "图片 {size} 字节超过单图 {} 字节上限，未注入视觉输入",
            common::mime::MAX_VISION_IMAGE_BYTES
        ));
    }
    if current_images >= MAX_IMAGES_PER_MESSAGE {
        return Err(format!(
            "图像数量已达单条 {MAX_IMAGES_PER_MESSAGE} 张上限，未注入视觉输入"
        ));
    }
    Ok(vision_mime)
}

// ==================== RuntimeAwakening trait 实现 ====================

#[async_trait::async_trait]
impl RuntimeAwakening for RuntimeDomainImpl {
    /// 装配 Agent 的 Brain
    ///
    /// 根据 agent.kind 构造对应的 Brain：
    /// - Local: 通过 BrainDal.wake_brain 构造带 Cortex 的 Brain
    /// - External（Cli/Remote）: 构造不带 Cortex 的虚拟 Brain
    ///
    /// 工具不再在此层处理——agent.tools 保留全量工具，
    /// awaken/sleep_and_settle 时按场景过滤构建 ToolDescriptor 列表。
    ///
    /// 返回 enriched ctx：wake_brain 内部查询 ModelProvider 后会补充
    /// `model_provider_id` / `model_name`，调用方应使用返回的 ctx 替换原 ctx，
    /// 保证后续 awaken/think 链路的 ctx 字段完整（避免监控日志缺 model_name）。
    async fn wake_agent_brain(
        &self,
        ctx: RequestContext,
        agent: &mut Agent,
    ) -> Result<RequestContext> {
        // 幂等：brain 已装配则直接返回原 ctx（无需再 enrich provider 字段）
        if agent.brain.is_some() {
            return Ok(ctx);
        }

        let ctx = enrich_ctx!(&ctx, &*agent);

        // 工具不再分离：所有工具保留在 agent.tools 中，
        // awaken/sleep_and_settle 时按场景过滤展示，ToolDescriptor 列表在 think 时构建。
        //
        // TODO(brain-cache): 目前每条消息都重新加载 agent 并重建 Brain，
        // 存在性能浪费。若未来引入 brain 缓存，需重新评估 ctx 新鲜度问题。
        let mut brain = self
            .brain_dal()
            .wake_brain(ctx.clone(), &agent.po, Vec::new())
            .await?;

        // K7：小脑调用配额 = 本 run 起点的 resolved 大脑轮次
        // （runtime_config 非 0 取它，否则取系统配置 `[agent].max_thinking_rounds`）。
        // Brain 每条消息重建 ⇒ 配额天然 per-run、不跨 run 累积；超限后各决策点
        // 一律静默走原逻辑（与超时 / 失败同语义）。
        brain.cerebellum_quota = std::sync::Arc::new(crate::models::brain::CerebellumQuota::new(
            super::types::config_resolve::max_thinking_rounds(agent),
        ));

        // 从 brain.model_provider 提取配置重新 enrich ctx（仅 Local agent 有值），
        // 保证返回的 ctx 含 model_provider_id / model_name（供 awaken 的统计/trace 使用）。
        // 外部 agent（Cli/Remote）无 model_provider，ctx 保持原样。
        let ctx = match brain.model_provider.as_ref() {
            Some(provider) => enrich_ctx!(&ctx, provider),
            None => ctx,
        };

        // 入口留痕：消费侧调用本函数之前打的是 "brain not initialized, auto
        // waking brain"，这行与它成对 —— 两行之间只剩 wake_brain 的两次 DB 读。
        // 「置忙后零进展」类故障里，哪行在场就把冻结窗口对半切开：
        // 只有上行 ⇒ 冻在 wake_brain；两行都在 ⇒ 冻在更下游。
        //
        crate::log_info!(
            &ctx,
            "wake_agent_brain",
            "brain woken, agent_id={}, kind={:?}, model_provider={}",
            agent.po.id,
            brain.kind,
            brain
                .model_provider
                .as_ref()
                .map(|p| p.id.clone())
                .unwrap_or_default(),
        );
        agent.set_brain(brain);

        // 返回 enriched ctx（含 ModelProvider 字段：model_provider_id / model_name）
        Ok(ctx)
    }

    /// 唤醒 Agent：一次完整思考生命周期的执行入口
    ///
    /// 编排已收敛到 [`lifecycle::standard::StandardLifecycle`]：Trace 准备 / 图依赖
    /// 装配 / 结果映射都在生命周期钩子里，由 [`TurnRunner`] 保证
    /// `prepare → execute → finish` 的顺序与「收尾恰好一次」。
    ///
    /// ⚠️ 忙碌状态 / 压缩回环 / 统计上报 / 异常兜底仍在 [`legacy_awaken`] 图编排内，
    /// 这里只做「输入 → 生命周期 → 结果」的转换。
    async fn awaken(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        message: &Message,
        options: &ThinkingOptions,
    ) -> Result<AwakeningResult> {
        let turn = super::lifecycle::LifecycleTurn::new(ctx, ThinkingScene::Awaken)
            .with_agent(agent.clone())
            .with_message(message.clone())
            .with_options(options.clone());
        let mut lifecycle =
            super::lifecycle::standard::StandardLifecycle::new(Arc::new(self.clone()));
        super::lifecycle::TurnRunner::new(&mut lifecycle, turn)
            .run()
            .await?;
        lifecycle
            .take_outcome()
            .ok_or_else(|| common::error::err!(Internal, "awaken 生命周期未产出结果"))
    }

    /// 扫描全部未沉淀短期记忆，按上下文预算分批沉淀（与 awaken 对称）
    ///
    /// awaken 是醒来响应外部消息，本方法是沉睡整理内部记忆。
    /// 主体在 [`legacy_settle`](super::legacy_settle) 图编排里：
    /// `prepare`（取一批 + 装配 Prompt）→ `settle`（思考 + 写 Trace）→ 回环，
    /// 直到没有未沉淀记忆才进 `finalize`。
    ///
    /// # 返回
    /// 本次真正沉淀的条数（仅 `Final` 终态的批次才计入，并被标记为 Settled）。
    /// 溢出 / 超轮次 / 取消的批次一律不标记，记忆保持 Active 交给下一次。
    async fn settle_pending(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        options: &ThinkingOptions,
        settle_limit: usize,
    ) -> Result<usize> {
        let turn = super::lifecycle::LifecycleTurn::new(ctx, ThinkingScene::Settle)
            .with_agent(agent.clone())
            .with_options(options.clone());
        let mut lifecycle =
            super::lifecycle::settle::SettleLifecycle::new(Arc::new(self.clone()), settle_limit);
        super::lifecycle::TurnRunner::new(&mut lifecycle, turn)
            .run()
            .await?;
        Ok(lifecycle.take_settled_count().unwrap_or_default())
    }

    async fn analyze_input_intent(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        message: &Message,
        options: &ThinkingOptions,
    ) -> Result<IntentAnalysis> {
        let turn = super::lifecycle::LifecycleTurn::new(ctx, ThinkingScene::IntentAnalyze)
            .with_agent(agent.clone())
            .with_message(message.clone())
            .with_options(options.clone());
        let mut lifecycle = super::lifecycle::intent::IntentLifecycle::new(Arc::new(self.clone()));
        super::lifecycle::TurnRunner::new(&mut lifecycle, turn)
            .run()
            .await?;
        lifecycle
            .take_result()
            .ok_or_else(|| common::error::err!(Internal, "intent 生命周期未产出结果"))
    }
}

/// 上报到 `AgentAwakeEvent.exit_reason` 的错误原因最大字符数。
pub(crate) const AGENT_AWAKE_REASON_LIMIT: usize = 200;

/// 工作空间路径的唯一计算入口（意图识别与正式装配共用，保证 base 逐字节一致）
///
/// 返回 `(default, user_home, user_shared, user_agent, agent, project)`，
/// 与 `PromptBuilder::workspace_context` 的入参顺序一致。
pub(crate) fn workspace_path_args(
    ctx: &RequestContext,
    agent_id: &str,
    project_id: Option<&str>,
) -> (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let base = crate::config::get().base_data_path();
    let uid = ctx.uid();
    let uid_ref = if uid.is_empty() {
        None
    } else {
        Some(uid.as_str())
    };
    let default_workspace = paths::default_workspace(&base, uid_ref, Some(agent_id))
        .to_string_lossy()
        .to_string();
    let user_home = if uid.is_empty() {
        paths::users_root_dir(&base).to_string_lossy().to_string()
    } else {
        paths::user_home(&base, &uid).to_string_lossy().to_string()
    };
    let user_shared_workspace = if uid.is_empty() {
        default_workspace.clone()
    } else {
        paths::user_shared_workspace(&base, &uid)
            .to_string_lossy()
            .to_string()
    };
    let user_agent_workspace = if uid.is_empty() {
        None
    } else {
        Some(
            paths::user_agent_workspace(&base, &uid, agent_id)
                .to_string_lossy()
                .to_string(),
        )
    };
    let agent_workspace = Some(
        paths::agent_workspace(&base, agent_id)
            .to_string_lossy()
            .to_string(),
    );
    let project_workspace = match (project_id, !uid.is_empty()) {
        (Some(project_id), true) => Some(
            paths::user_project_workspace(&base, &uid, project_id)
                .to_string_lossy()
                .to_string(),
        ),
        _ => None,
    };
    (
        default_workspace,
        user_home,
        user_shared_workspace,
        user_agent_workspace,
        agent_workspace,
        project_workspace,
    )
}

/// 两阶段共享 base 的装配入参
///
/// 意图识别与正式装配都必须只通过 [`fill_prompt_base`] 挂载这段内容：
/// 两边的字段集合、顺序、渲染路径相同，才能保证 Phase 2 的请求前缀
/// 与 Phase 1 初始 Prompt 逐字节一致（prompt cache 才可能命中）。
pub(crate) struct PromptBaseInput<'a> {
    pub ctx: &'a RequestContext,
    pub agent: &'a Agent,
    pub message: &'a Message,
    pub options: &'a ThinkingOptions,
    /// 两阶段都用主 trace_id；`intent-{trace}` 只用于事件子轨迹
    pub trace_id: &'a str,
    pub recent_memories: &'a [Memory],
    /// 正常唤醒语义召回的记忆摘要（reflex 传空，行为不变）
    pub memory_recall: &'a [String],
    /// 正常唤醒统一前序消息（reflex 传空，行为不变）
    pub prior_messages: &'a PriorMessages,
    /// 全量已安装技能（两阶段完全一致，不按场景裁剪）
    pub skills: &'a [SkillPo],
    /// 压缩摘要（仅在压缩回环后由正式装配传入）
    pub compacted: Option<&'a str>,
    /// 更早记忆参考（仅在已压缩时由正式装配传入）
    pub past_memories: &'a [String],
    pub message_thread: &'a [String],
    pub resource_lines: &'a [String],
    pub vision_parts: &'a [ImagePart],
}

/// 唯一 base 装配：System（人设 + 技能 + 最终回复规范）+ 公共上下文 +
/// 历史/压缩 + 消息链 + 资源/视觉 + trace + 当前消息
///
/// ⚠️ 这里**不得**出现意图分析结果、检索知识、思维方法或执行指令：
/// 那些属于「意图之后才确定」的追加内容，必须留在意图尾部或执行段。
pub(crate) async fn fill_prompt_base(builder: &mut dyn PromptBuilder, input: PromptBaseInput<'_>) {
    builder.current_trace_id(input.trace_id);
    builder.system_prompt(input.agent);
    builder.skills(input.skills);
    let (default, user_home, user_shared, user_agent, agent, project) = workspace_path_args(
        input.ctx,
        &input.agent.po.id,
        input.options.project.as_ref().map(|p| p.po.id.as_str()),
    );
    builder.workspace_context(default, user_home, user_shared, user_agent, agent, project);
    if let Some(project) = &input.options.project {
        builder.project_context(project);
    }
    if let Some(task) = &input.options.task {
        builder.task_context(task);
    }
    if let Some(user) = &input.options.user_profile {
        builder.user_profile(user);
    }
    // 本体词表（记忆图谱用词约定），三场景共用挂载点
    mount_ontology_lexicon(input.ctx, builder).await;
    // reflex 仍走原「索引计划 + 历史对话」口径；正常唤醒传空数组，不再灌整块记忆索引。
    // 索引计划预算 = Agent 压缩阈值 × 10%，T0 取入站消息时间 —— 两阶段同源。
    if !input.recent_memories.is_empty() {
        builder.set_memory_index_plan(MemoryIndexPlan::build(
            input.recent_memories,
            Some(input.message.po.created_at),
            memory_index_budget_for(input.agent),
            crate::pkg::tokens::estimate_tokens,
        ));
        builder.history(input.recent_memories);
    }
    // 正常唤醒：语义召回摘要 + 统一前序消息（链 / 同会话）
    builder.memory_recall(input.memory_recall);
    if !input.prior_messages.is_empty() {
        builder.prior_messages(
            &input.prior_messages.items,
            input.prior_messages.scope,
            input.prior_messages.oldest_ts_ms,
        );
    }
    if let Some(compacted) = input.compacted {
        builder.compacted_context(compacted);
    }
    if !input.past_memories.is_empty() {
        builder.past_memories_reference(input.past_memories);
    }
    if !input.resource_lines.is_empty() {
        builder.set_resource_context_lines(input.resource_lines.to_vec());
    }
    // 本轮动态指引（回复仲裁 + 协作压力）独立成 append-only 尾部区块：不能
    // 并入【资源上下文】，更不能插到消息链 / 历史等稳定区块之前（会作废其后
    // 全部 prefix cache）。两阶段共用本函数装配 base，指引行因此在 Phase1/Phase2
    // 间天然一致。
    if !input.options.turn_guidance_lines.is_empty() {
        builder.set_turn_guidance_lines(input.options.turn_guidance_lines.clone());
    }
    if !input.vision_parts.is_empty() {
        builder.set_current_message_vision(input.vision_parts.to_vec());
    }
    builder.current_message(input.message);
    builder.message_thread(input.message_thread);
}

/// 当前消息业务上下文：消息链 + 资源行 + 视觉 parts
///
/// 意图识别与正式装配都从这里取同一份数据，避免两阶段各查一次、结果漂移。
/// 四块都是可选增强：查询失败只记日志并降级为空，不阻断唤醒主流程。
pub(crate) struct MessageBusinessBlocks {
    /// 消息链上下文（reflex 专用；正常唤醒不再消费）
    pub thread: Vec<String>,
    /// 正常唤醒统一前序（链 / 同会话）
    pub prior: PriorMessages,
    pub resource_lines: Vec<String>,
    /// 锚点 + 本批吸收消息的视觉 parts（共用 4 张上限）
    pub vision_parts: Vec<ImagePart>,
    /// 仅本批吸收消息贡献的视觉 parts（Phase 2 seed / 续跑追加去重合并用）
    pub injected_vision_parts: Vec<ImagePart>,
}

/// `extra_attachment_ids` 来自 [`super::inbox::InboxState::absorbed_attachment_ids`]：
/// 同批带图补充消息的图片在这里合并进锚点的视觉输入，而不是另起一条多模态消息。
///
/// `thread` 与 `prior` 同源取数、两处消费：reflex 只认 `thread`，正常唤醒只认 `prior`，
/// 这样反射口径零改动，正常链路也不会再把整块历史记忆灌进 Prompt。
pub(crate) async fn fetch_message_business_blocks(
    ctx: &RequestContext,
    agent_id: &str,
    message: &Message,
    extra_attachment_ids: &[String],
    prior_limit: usize,
) -> MessageBusinessBlocks {
    let thread = match fetch_message_thread(ctx, message).await {
        Ok(items) => items,
        Err(e) => {
            log_warn!(
                ctx,
                "awaken",
                "fetch message thread failed (message_id={}): {:?}",
                message.po.id,
                e
            );
            Vec::new()
        }
    };
    let prior = fetch_prior_messages(ctx, message, agent_id, prior_limit).await;
    let (mut resource_lines, vision_parts, injected_vision_parts) =
        resolve_message_resources(ctx, message, extra_attachment_ids).await;
    append_attachment_description_guidance(message, &mut resource_lines);
    MessageBusinessBlocks {
        thread,
        prior,
        resource_lines,
        vision_parts,
        injected_vision_parts,
    }
}

/// 当前消息携带附件时，向资源上下文追加「写摘要」引导行
///
/// 意图分析阶段与正式装配共用同一份资源行，因此引导也必须由这里统一挂载。
fn append_attachment_description_guidance(message: &Message, lines: &mut Vec<String>) {
    if message.from_role() != common::enums::MessageRole::User {
        return;
    }
    if message.attachment_ref_ids().is_empty() {
        return;
    }

    lines.push(format!(
        concat!(
            "附件描述与用途要求：每一条资源行里的附件都应补全摘要，便于以后按内容搜索和复用。" ,
            "① 已带「摘要」的附件默认直接复用，不必重复识别；但若结合本次用户文字或上下文判断摘要失准（与实际内容不符、或用途已变化），应重新识别并调用工具 `save_attachment_description` 覆盖。" ,
            "② 没有摘要的附件，识别后调用该工具写入——`attachment_id` 取资源行括号内的 id；`content` 写客观内容描述，`usage` 写结合用户文字推断的用途，`message_id` 填当前消息 ID `{}`；再次调用即覆盖旧值。" ,
            "③ 按文件类型取信息：图片已内联为视觉输入，可直接看图描述；文本类（md/txt/json/csv/代码等）用 `get_attachment_content` 读内容（仅 UTF-8 文本、上限 64KB）后再写；视频/音频/PDF/压缩包及其它二进制文件无法读取内容，也要基于文件名、MIME、大小与用户上下文写客观的可见信息，并在描述里如实说明「内容未能读取」——**禁止凭空编造没有依据的内容**。" ,
            "④ 无论哪种类型都尽量把 `content`（描述）和 `usage`（用途）都写上，确实无法判断用途时可留空但描述必填。" ,
            "需要完整摘要或用途时用 `get_attachment` 查询；`get_attachment_content` 只读文本文件。"
        ),
        message.po.id
    ));
}

/// 消息链上下文：尾部最多保留的近期消息条数（链头永远保留，见 fetch_message_thread）。
const MESSAGE_THREAD_RECENT_KEEP: usize = 6;

/// 尾部窗口每页扫描条数：比 K 多 1，给当前消息 / 被过滤项留出推进空间。
///
/// 单页不足 K 条时继续按 `offset` 向更早翻页，直到凑满 K 条或链已耗尽。
const MESSAGE_THREAD_SCAN_PAGE: usize = MESSAGE_THREAD_RECENT_KEEP + 1;

/// 拉取当前消息所属消息链的上下文条目（供 PromptBuilder 注入【消息链上下文】区块）。
///
/// 组装策略：链头消息（root，话题起点）信息量最大，永远保留；
/// 尾部保留最近 [`MESSAGE_THREAD_RECENT_KEEP`] 条（时间正序，紧邻当前消息）；
/// 中间被截断的部分由区块文案引导 Agent 用 list_messages 按 root_id 自行查询。
/// 当前消息自身已由【当前消息】区块承载，这里排除避免重复。
///
/// ⚠️ 两个必须同时成立的口径（否则「最近」会静默退化成「最早」）：
/// 1. **锚点上界**：只取 `created_at <= 当前消息` 的链内消息，晚于锚点的消息
///    属于本轮新输入，只能由收件箱走执行段追加，不能混进 base 前缀；
/// 2. **倒序取 K 再反转**：旧实现 `created_at ASC + LIMIT 60` 拿到的是**最早**
///    60 条，长链下尾部 6 条根本不是最近 6 条。
pub(crate) async fn fetch_message_thread(
    ctx: &RequestContext,
    message: &Message,
) -> Result<Vec<String>> {
    use crate::service::dao::message::MessageQuery;

    let Some(root_id) = message.po.root_id.as_deref() else {
        return Ok(Vec::new());
    };
    let dal = crate::service::dal::message::dal();

    // 链头单独按 id 取：稳定、且不会被尾部窗口挤掉
    let head = if root_id == message.po.id {
        None
    } else {
        dal.query(
            ctx.clone(),
            MessageQuery {
                id: Some(root_id.to_string()),
                organization_id: message.po.organization_id.clone(),
                ..Default::default()
            },
        )
        .await?
        .into_iter()
        .next()
    };

    // `created_before` 是开区间：`created_at + 1` 把锚点同毫秒消息也纳入，
    // 同毫秒的先后再由 id 在 `select_thread_items` 里裁定。
    //
    // 不能只取一页 K+1：链内可能夹着当前消息、同毫秒且 id 更大的消息或 Recalled，
    // 这些都会被过滤掉。这里按 offset 向更早翻页，直到凑满 K 条或链已耗尽，
    // 保证「最近 K 条」是真正的最近 K 条有效消息。
    let mut recent_desc: Vec<crate::models::message::MessagePo> =
        Vec::with_capacity(MESSAGE_THREAD_RECENT_KEEP);
    let mut offset = 0usize;
    loop {
        let batch = dal
            .query(
                ctx.clone(),
                MessageQuery {
                    root_id: Some(root_id.to_string()),
                    organization_id: message.po.organization_id.clone(),
                    created_before: Some(message.po.created_at.saturating_add(1)),
                    // 同毫秒用 id 兜底排序：反向 + 再在内存反转后正好是 (created_at, id) 正序，
                    // 与 `select_thread_items` 的过滤裁定口径一致。
                    order_by: Some("created_at DESC, id DESC".to_string()),
                    limit: Some(MESSAGE_THREAD_SCAN_PAGE),
                    offset: Some(offset),
                    ..Default::default()
                },
            )
            .await?;
        let batch_len = batch.len();
        for m in batch {
            if thread_message_precedes_anchor(&m.po, &message.po) {
                recent_desc.push(m.po);
                if recent_desc.len() >= MESSAGE_THREAD_RECENT_KEEP {
                    break;
                }
            }
        }
        if recent_desc.len() >= MESSAGE_THREAD_RECENT_KEEP || batch_len < MESSAGE_THREAD_SCAN_PAGE {
            break;
        }
        offset += batch_len;
    }

    Ok(select_thread_items(
        head.map(|m| m.po),
        recent_desc,
        &message.po,
    ))
}

/// 正常唤醒统一消费的前序消息上下文
///
/// 有消息链时首条是链头，其余是链内最近消息；无链时是同会话最近 N 条。
/// `oldest_ts_ms` 是窗口最早一条的时间，供提示词引导 Agent 继续前翻。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PriorMessages {
    pub(crate) scope: PriorMessageScope,
    pub(crate) items: Vec<String>,
    pub(crate) oldest_ts_ms: Option<i64>,
}

impl PriorMessages {
    fn new(scope: PriorMessageScope, items: Vec<String>, oldest_ts_ms: Option<i64>) -> Self {
        Self {
            scope,
            items,
            oldest_ts_ms,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// 拉当前消息的前序上下文：有链 = 链头 + 最近 `limit-1` 条；无链 = 同会话最近 `limit` 条。
///
/// 两路取数失败都只降级为空、不阻断唤醒；链分支命中脏数据（取不到任何条目）时
/// 回退会话分支，避免「有 root_id 却一条前序都没有」。
pub(crate) async fn fetch_prior_messages(
    ctx: &RequestContext,
    message: &Message,
    agent_id: &str,
    limit: usize,
) -> PriorMessages {
    if limit == 0 {
        return PriorMessages::new(PriorMessageScope::Conversation, Vec::new(), None);
    }
    // `root_id == self` 是普通消息（新链的根就是自身），不能当「有链」处理
    let root_id = message
        .po
        .root_id
        .as_deref()
        .filter(|id| *id != message.po.id);
    if let Some(root_id) = root_id {
        match fetch_prior_chain(ctx, message, root_id, limit).await {
            Ok(prior) if !prior.is_empty() => return prior,
            Ok(_) => {}
            Err(e) => log_warn!(
                ctx,
                "awaken",
                "fetch prior chain failed (message_id={}): {:?}",
                message.po.id,
                e
            ),
        }
    }
    match fetch_prior_conversation(ctx, message, agent_id, limit).await {
        Ok(prior) => prior,
        Err(e) => {
            log_warn!(
                ctx,
                "awaken",
                "fetch prior conversation failed (message_id={}): {:?}",
                message.po.id,
                e
            );
            PriorMessages::new(PriorMessageScope::Conversation, Vec::new(), None)
        }
    }
}

/// 链内前序：链头按 id 单独取，尾部倒序翻页凑满 `limit-1` 条（时间正序）。
async fn fetch_prior_chain(
    ctx: &RequestContext,
    message: &Message,
    root_id: &str,
    limit: usize,
) -> Result<PriorMessages> {
    use crate::service::dao::message::MessageQuery;

    let dal = crate::service::dal::message::dal();
    let head = if root_id == message.po.id {
        None
    } else {
        dal.query(
            ctx.clone(),
            MessageQuery {
                id: Some(root_id.to_string()),
                organization_id: message.po.organization_id.clone(),
                ..Default::default()
            },
        )
        .await?
        .into_iter()
        .next()
        .map(|m| m.po)
    };

    let tail_keep = limit.saturating_sub(1);
    let page = tail_keep.saturating_add(1).max(1);
    let mut recent_desc = Vec::with_capacity(tail_keep);
    let mut offset = 0usize;
    loop {
        let batch = dal
            .query(
                ctx.clone(),
                MessageQuery {
                    root_id: Some(root_id.to_string()),
                    organization_id: message.po.organization_id.clone(),
                    created_before: Some(message.po.created_at.saturating_add(1)),
                    order_by: Some("created_at DESC, id DESC".to_string()),
                    limit: Some(page),
                    offset: Some(offset),
                    ..Default::default()
                },
            )
            .await?;
        let batch_len = batch.len();
        for m in batch {
            if thread_message_precedes_anchor(&m.po, &message.po) {
                recent_desc.push(m.po);
                if recent_desc.len() >= tail_keep {
                    break;
                }
            }
        }
        if recent_desc.len() >= tail_keep || batch_len < page {
            break;
        }
        offset += batch_len;
    }

    let items = select_thread_items_with_keep(head, recent_desc, &message.po, tail_keep);
    // 链分支用 root_id 查整条链，before_timestamp 不适用
    Ok(PriorMessages::new(PriorMessageScope::Chain, items, None))
}

/// 同会话前序：按「由窄到宽」的会话边界倒序翻页，凑满 `limit` 条（时间正序）。
async fn fetch_prior_conversation(
    ctx: &RequestContext,
    message: &Message,
    agent_id: &str,
    limit: usize,
) -> Result<PriorMessages> {
    let dal = crate::service::dal::message::dal();
    let page = limit.saturating_add(1).max(1);
    let mut recent_desc = Vec::with_capacity(limit);
    let mut offset = 0usize;
    loop {
        let batch = dal
            .query(
                ctx.clone(),
                build_prior_message_query(message, agent_id, offset, page),
            )
            .await?;
        let batch_len = batch.len();
        for m in batch {
            if thread_message_precedes_anchor(&m.po, &message.po) {
                recent_desc.push(m.po);
                if recent_desc.len() >= limit {
                    break;
                }
            }
        }
        if recent_desc.len() >= limit || batch_len < page {
            break;
        }
        offset += batch_len;
    }

    let (items, oldest_ts_ms) = select_conversation_items(recent_desc, &message.po, limit);
    Ok(PriorMessages::new(
        PriorMessageScope::Conversation,
        items,
        oldest_ts_ms,
    ))
}

/// 纯函数：会话分支的查询字段组合（由窄到宽：chat_id → project+task → 默认会话）
///
/// 所有分支强制 `organization_id` + 锚点上界 + 同毫秒 id 兜底排序；
/// 默认会话的 `project_id="__default__"` 由 DAO 翻译为 `IS NULL`。
fn build_prior_message_query(
    message: &Message,
    agent_id: &str,
    offset: usize,
    page: usize,
) -> crate::service::dao::message::MessageQuery {
    use crate::service::dao::message::MessageQuery;

    let po = &message.po;
    let mut query = MessageQuery {
        organization_id: po.organization_id.clone(),
        created_before: Some(po.created_at.saturating_add(1)),
        order_by: Some("created_at DESC, id DESC".to_string()),
        limit: Some(page),
        offset: Some(offset),
        ..Default::default()
    };
    if let Some(chat_id) = po.chat_id.as_deref().filter(|id| !id.trim().is_empty()) {
        // chat_id 已是外部会话（群 / 私聊）的强边界：群聊里各成员的 root_user_id
        // 不同（按发送者落库），再叠加 root_user_id / participants 反而会切掉群里
        // 其他人的发言，破坏话题连贯。这里保持会话级隔离，不加身份过滤。
        query.chat_id = Some(chat_id.to_string());
    } else if let Some(project_id) = po.project_id.as_deref().filter(|id| !id.trim().is_empty()) {
        query.project_id = Some(project_id.to_string());
        match po.task_id.as_deref().filter(|id| !id.trim().is_empty()) {
            Some(task_id) => query.task_id = Some(task_id.to_string()),
            None => query.task_id_is_null = true,
        }
        // 项目 / 任务是协作面：同项目其他 Agent、其他用户的消息会混进来。
        // 收窄到「当前 Agent ↔ 对端」且同一归属用户，与默认会话口径一致。
        apply_prior_identity_filters(&mut query, po, agent_id);
    } else {
        query.project_id = Some("__default__".to_string());
        apply_prior_identity_filters(&mut query, po, agent_id);
    }
    query
}

/// 给前序消息查询叠加身份过滤：归属用户 + 「当前 Agent ↔ 对端」双向参与者。
///
/// `participants` 在 DAO 里是 `from_id IN (...) AND to_id IN (...)`，集合取
/// `[当前 Agent, 对端]` 即可把同项目里别的 Agent / 别人的对话挡在外面。
/// 对端规则：发送方就是当前 Agent 时取 `to_id`，否则取 `from_id`。
fn apply_prior_identity_filters(
    query: &mut crate::service::dao::message::MessageQuery,
    po: &crate::models::message::MessagePo,
    agent_id: &str,
) {
    let root_user_id = po.root_user_id.trim();
    if !root_user_id.is_empty() {
        query.root_user_id = Some(root_user_id.to_string());
    }
    let counterpart = if po.from_id == agent_id {
        po.to_id.as_str()
    } else {
        po.from_id.as_str()
    };
    let mut participants = vec![agent_id.to_string()];
    if !counterpart.is_empty() && counterpart != agent_id {
        participants.push(counterpart.to_string());
    }
    query.participants = Some(participants);
}

/// 纯函数：从倒序会话窗口选出时间正序的前序消息，并给出最早一条的时间戳。
fn select_conversation_items(
    recent_desc: Vec<crate::models::message::MessagePo>,
    anchor: &crate::models::message::MessagePo,
    limit: usize,
) -> (Vec<String>, Option<i64>) {
    let mut recent: Vec<_> = recent_desc
        .into_iter()
        .rev()
        .filter(|m| thread_message_precedes_anchor(m, anchor))
        .collect();
    if recent.len() > limit {
        recent.drain(..recent.len() - limit);
    }

    let mut items = Vec::with_capacity(recent.len());
    let mut seen = std::collections::HashSet::new();
    let mut oldest_ts_ms = None;
    for m in recent {
        if !seen.insert(m.id.clone()) {
            continue;
        }
        // 只记窗口最早一条：下面遍历是时间正序，后续赋值会把它变成「最新」
        if oldest_ts_ms.is_none() {
            oldest_ts_ms = Some(m.created_at);
        }
        items.push(m.to_prompt());
    }
    (items, oldest_ts_ms)
}

/// 纯函数：从「链头 + 倒序尾部窗口」选出最终注入的消息（时间正序）。
///
/// 单独抽出来是为了能在不打 DB 的前提下验证两个边界：
/// 锚点之后（同毫秒按 id）的消息必须被剔除；超长链保留的是**最近** K 条。
fn select_thread_items(
    head: Option<crate::models::message::MessagePo>,
    recent_desc: Vec<crate::models::message::MessagePo>,
    anchor: &crate::models::message::MessagePo,
) -> Vec<String> {
    select_thread_items_with_keep(head, recent_desc, anchor, MESSAGE_THREAD_RECENT_KEEP)
}

/// 可指定尾部保留条数的版本：正常唤醒按配置走链分支时复用，reflex 仍走固定 6 条。
fn select_thread_items_with_keep(
    head: Option<crate::models::message::MessagePo>,
    recent_desc: Vec<crate::models::message::MessagePo>,
    anchor: &crate::models::message::MessagePo,
    tail_keep: usize,
) -> Vec<String> {
    let mut recent: Vec<_> = recent_desc
        .into_iter()
        .rev()
        .filter(|m| thread_message_precedes_anchor(m, anchor))
        .collect();
    if recent.len() > tail_keep {
        recent.drain(..recent.len() - tail_keep);
    }

    let mut items = Vec::with_capacity(recent.len() + 1);
    let mut seen = std::collections::HashSet::new();
    if let Some(head) =
        head.filter(|h| h.id != anchor.id && h.status != common::enums::MessageStatus::Recalled)
    {
        seen.insert(head.id.clone());
        items.push(head.to_prompt());
    }
    for m in recent {
        if seen.insert(m.id.clone()) {
            items.push(m.to_prompt());
        }
    }
    items
}

/// 链内消息是否位于锚点之前（含同毫秒但 id 更小者）
fn thread_message_precedes_anchor(
    m: &crate::models::message::MessagePo,
    anchor: &crate::models::message::MessagePo,
) -> bool {
    if m.id == anchor.id || m.status == common::enums::MessageStatus::Recalled {
        return false;
    }
    (m.created_at, m.id.as_str()) < (anchor.created_at, anchor.id.as_str())
}

/// 截断错误原因文本，避免过长动态文本进入 metric 造成存储膨胀与聚合碎片化。
pub(crate) fn truncate_reason(msg: &str, max_chars: usize) -> String {
    let trimmed = msg.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let taken: String = trimmed.chars().take(max_chars).collect();
    format!("{taken}...")
}
#[cfg(test)]
#[path = "awakening_tests.rs"]
mod tests;
