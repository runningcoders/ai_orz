//! 外部 Agent 一次性派单（无思考循环）
//!
//! 「外包」语义下的三步线性流程：
//! 1. 准备任务目录与输入路径索引，用 [`ExternalPromptBuilder`] 一次性拼全量任务书；
//! 2. 交给 [`ExternalSessionDao`] 按协议派单并等待交付；
//! 3. 回扫任务产出目录、主动注册为任务产物，再包装成 `AwakeningResult` 交回内部链路。
//!
//! 输入侧只做路径索引、不做拷贝；不装配 Brain、不构建 tool_descriptors、
//! 不跑 think_loop / 小脑 / 退出脚本。

use super::awakening::{fetch_prior_messages, resolve_message_resources};
use super::busy_guard::BusyGuard;
use super::external_workspace::{
    ExternalTaskWorkspace, INLINE_SECTION_LIMIT, register_outputs, resolve_input_refs,
    scan_output_files,
};
use super::memory::recall_keyword_with_prior;
use super::think_trace::{TraceFinishGuard, TraceSink};
use super::types::{ThinkingOptions, config_resolve};
use super::{AwakeningResult, RoundCollected, RuntimeDomainImpl};
use crate::models::agent::Agent;
use crate::models::message::Message;
use crate::models::prompt_builder::PromptBuilder;
use crate::pkg::RequestContext;
use crate::pkg::paths;
use crate::service::dal::agent::{ContextSection, ExternalPromptBuilder};
use common::enums::{MemoryType, ThinkingScene};
use common::error::Result;
use std::path::PathBuf;

/// 外包模式前序消息下限（比内部「索引 + 按需翻」给得更多）
const EXTERNAL_PRIOR_MESSAGES: usize = 30;
/// 外包模式记忆召回下限
const EXTERNAL_MEMORY_TOP_K: usize = 10;
/// 外包模式知识召回条数
const EXTERNAL_KNOWLEDGE_TOP_K: usize = 10;

/// 走外部 Agent 派单分支，产出与内部唤醒同形的 AwakeningResult
pub(crate) async fn run_external_dispatch(
    domain: &RuntimeDomainImpl,
    ctx: RequestContext,
    agent: &Agent,
    message: &Message,
    options: &ThinkingOptions,
) -> Result<AwakeningResult> {
    // 消费侧 try_set_busy 已占槽；与内部 lifecycle 一样用 RAII guard 兜底释放，
    // 任何 ? 早退（含派单失败）都不会让 Agent 永久停在 Busy。
    let _busy_guard = BusyGuard::new(agent.po.id.clone());

    let agent_id = agent.po.id.clone();
    let task_id = options
        .task
        .as_ref()
        .map(|t| t.po.id.clone())
        .or_else(|| message.po.task_id.clone())
        .unwrap_or_else(|| message.po.id.clone());
    let project_id = options
        .project
        .as_ref()
        .map(|p| p.po.id.clone())
        .or_else(|| message.po.project_id.clone())
        .unwrap_or_default();

    // 轨迹身份：与内部唤醒同场景，供查询侧按 (agent_id, run_id, scene) 归并
    let trace_id = format!(
        "external-{}-{}",
        message.po.id,
        common::constants::utils::current_timestamp_ms()
    );
    let trace_sink = TraceSink::new(&agent_id, &trace_id, ThinkingScene::Awaken.as_str())
        .with_scope(
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(task_id.as_str()),
        );
    let mut trace_guard = TraceFinishGuard::new(trace_sink.clone(), "completed");

    // 1. 目录交接面：创建任务目录与超长正文落盘目录（清理上次残留）
    let workspace = ExternalTaskWorkspace::prepare(&ctx, &agent_id, &task_id).await;
    let base = crate::config::get().base_data_path();
    let uid = ctx.uid();
    let uid_ref = (!uid.is_empty()).then_some(uid.as_str());
    let project_dir =
        (!project_id.is_empty()).then(|| paths::user_project_workspace(&base, &uid, &project_id));
    let agent_dir = uid_ref.map(|u| paths::user_agent_data_dir(&base, u, &agent_id));
    let agent_workspace_dir = uid_ref.map(|u| paths::user_agent_workspace(&base, u, &agent_id));

    // 2. 全量上下文取数：前序消息、资源行、记忆、知识、输入路径索引（不复制文件）
    let prior_limit = config_resolve::prior_messages_limit(agent).max(EXTERNAL_PRIOR_MESSAGES);
    let prior = fetch_prior_messages(&ctx, message, &agent_id, prior_limit).await;
    let (resource_lines, _, _) = resolve_message_resources(&ctx, message, &[]).await;
    let memory_recall = domain
        .recall_message_memories(
            ctx.clone(),
            &agent_id,
            message,
            &prior.items,
            config_resolve::memory_recall_top_k(agent).max(EXTERNAL_MEMORY_TOP_K),
        )
        .await;
    let knowledge = recall_knowledge(domain, &ctx, &agent_id, message, &prior.items).await;
    let mut input_refs: Vec<(String, Option<PathBuf>)> = resolve_input_refs(&ctx, options, message)
        .await
        .into_iter()
        .map(|r| (r.label, r.path))
        .collect();

    // 3. 组织任务书：全量上下文一次性拼装，超长区块落盘到 inputs/ 并给路径
    let mut builder = ExternalPromptBuilder::new();
    builder.current_trace_id(&trace_id);
    builder.system_prompt(agent);
    if let Some(project) = &options.project {
        builder.project_context(project);
    }
    if let Some(task) = &options.task {
        builder.task_context(task);
    }
    if let Some(user) = &options.user_profile {
        builder.user_profile(user);
    }
    builder.project_dir(project_dir);
    builder.agent_dir(agent_dir);
    builder.agent_workspace_dir(agent_workspace_dir);
    builder.task_dir(workspace.task_dir.clone());
    builder.inputs_dir(workspace.inputs_dir.clone());
    push_bounded_context(
        &ctx,
        &workspace,
        &mut builder,
        ContextSection::Memory,
        &memory_recall,
        "memory",
        &mut input_refs,
    )
    .await;
    push_bounded_context(
        &ctx,
        &workspace,
        &mut builder,
        ContextSection::Knowledge,
        &knowledge,
        "knowledge",
        &mut input_refs,
    )
    .await;
    push_bounded_context(
        &ctx,
        &workspace,
        &mut builder,
        ContextSection::PriorMessages,
        &prior.items,
        "prior_messages",
        &mut input_refs,
    )
    .await;
    push_bounded_context(
        &ctx,
        &workspace,
        &mut builder,
        ContextSection::Resource,
        &resource_lines,
        "resources",
        &mut input_refs,
    )
    .await;
    builder.input_refs(input_refs);
    builder.current_message(message);
    let prompt = builder.build();

    let protocol = agent.po.external_protocol().as_str();
    trace_sink.fact(
        "external_dispatch",
        serde_json::json!({
            "protocol": protocol,
            "prompt_len": prompt.len(),
            "message_id": message.po.id,
        }),
    );
    crate::log_info!(
        &ctx,
        "external_agent_dispatch",
        "agent_id={}, message_id={}, protocol={}, prompt_len={}",
        agent_id,
        message.po.id,
        protocol,
        prompt.len()
    );

    // 4. 一次性派单，等待外包交付（内部无循环）
    let content = match domain
        .external_agent_dal()
        .session()
        .dispatch(&ctx, &agent.po, &prompt)
        .await
    {
        Ok(content) => content,
        Err(e) => {
            trace_guard.set_reason("failed");
            return Err(e);
        }
    };

    // 5. 回扫任务产出目录，主动注册为任务产物
    let outputs = scan_output_files(&workspace.task_dir);
    let mut collected = RoundCollected::default();
    if !outputs.is_empty() {
        let resources = register_outputs(
            &ctx,
            &project_id,
            Some(task_id.as_str()),
            &agent_id,
            &outputs,
        )
        .await;
        crate::log_info!(
            &ctx,
            "external_agent_outputs_registered",
            "agent_id={}, task_id={}, files={}, artifacts={}",
            agent_id,
            task_id,
            outputs.len(),
            resources.len()
        );
        collected.record_resources(resources.iter().cloned());
        trace_sink.fact(
            "external_delivery",
            serde_json::json!({
                "output_len": content.len(),
                "output_files": outputs.len(),
                "artifact_ids": resources.iter().map(|r| &r.id).collect::<Vec<_>>(),
            }),
        );
    } else {
        trace_sink.fact(
            "external_delivery",
            serde_json::json!({
                "output_len": content.len(),
                "output_files": 0,
                "artifact_ids": [],
            }),
        );
    }

    // 6. 组织响应，交给消费侧回发给派单方
    Ok(AwakeningResult {
        agent_id,
        trace_ids: vec![trace_id],
        raw_input: prompt,
        raw_output: content,
        injected_ids: Vec::new(),
        collected,
        cancelled: false,
    })
}

/// 按区块注入完整正文；超过单行上限时落盘到 `inputs/` 并只给路径指针
async fn push_bounded_context(
    ctx: &RequestContext,
    workspace: &ExternalTaskWorkspace,
    builder: &mut ExternalPromptBuilder,
    section: ContextSection,
    items: &[String],
    filename: &str,
    input_refs: &mut Vec<(String, Option<PathBuf>)>,
) {
    if items.is_empty() {
        return;
    }
    let combined = items.join("\n");
    if combined.len() <= INLINE_SECTION_LIMIT {
        for item in items {
            builder.push_context_line(section, item.clone());
        }
        return;
    }
    if let Some(path) = workspace
        .spill(ctx, &format!("{filename}.md"), &combined)
        .await
    {
        input_refs.push((format!("{filename}（完整正文）"), Some(path.clone())));
        builder.push_context_line(
            section,
            format!(
                "（本区块正文较长，已完整落盘：{}，请直接读取）",
                path.display()
            ),
        );
    } else {
        for item in items {
            builder.push_context_line(section, item.clone());
        }
    }
}

/// 召回长期知识图谱节点（外包 Agent 不能调检索工具，由框架提前整理）
async fn recall_knowledge(
    domain: &RuntimeDomainImpl,
    ctx: &RequestContext,
    agent_id: &str,
    message: &Message,
    prior: &[String],
) -> Vec<String> {
    let keyword = recall_keyword_with_prior(message, prior);
    if keyword.trim().is_empty() {
        return Vec::new();
    }
    let search_ctx = ctx.to_builder().agent_id(agent_id).build();
    match domain
        .memory_dal()
        .search(
            search_ctx,
            crate::service::dao::memory::MemorySearch {
                keyword: Some(keyword),
                top_k: Some((EXTERNAL_KNOWLEDGE_TOP_K * 2) as i32),
                filters: crate::service::dao::memory::MemoryQuery {
                    agent_id: Some(agent_id.to_string()),
                    memory_type: Some(MemoryType::KnowledgeNode),
                    limit: Some(EXTERNAL_KNOWLEDGE_TOP_K * 2),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
    {
        Ok(memories) => memories
            .iter()
            .filter_map(|m| m.to_prompt_summary())
            .take(EXTERNAL_KNOWLEDGE_TOP_K)
            .collect(),
        Err(e) => {
            log_warn!(ctx, "external_knowledge_recall", "知识召回失败: {:?}", e);
            Vec::new()
        }
    }
}
