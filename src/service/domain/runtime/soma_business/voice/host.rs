//! 语音耳的生产装配：加载 Agent → 建槽位 → 开流 `VoiceStream` → 返回写端句柄
//!
//! 这是 WS handler（`handlers/voice/call_session.rs`）与中枢之间的唯一入口：
//! handler 不再自己做 ASR / 切句 / 落库，只拿着返回的 [`VoiceEarHandle`] 把
//! 音频帧 `send_audio(...).await` 进耳专属的有界通道（满则挂起 = 背压）。
//!
//! 装配步骤与 `consumer/message.rs` 的唤醒链同构（同一份 Agent 加载 + 大脑
//! 装配口径），差别只在最后一步：不是 `OrganismHost::wake`（提交消息），而是
//! `OrganismHost::voice_ear`（提交 `VoiceStream`，唤醒 `Lane::Voice` 常驻会话）。

use crate::models::cortex_types::ModelCallOptions;
use crate::pkg::RequestContext;
use crate::service::dal::agent::AgentFetchOptions;
use crate::service::domain::runtime::soma_business::host::OrganismHost;
use crate::service::domain::runtime::soma_business::voice::segmenter::DEFAULT_ASR_TIMEOUT_MS;
use crate::service::domain::runtime::soma_business::voice::state::VoiceEarHandle;
use common::error::{Result, err};
use std::time::Duration;

/// 装配一个 Agent 的语音耳并开启一次通话（`voice_id` = 通话任务 ID）
///
/// `call_context` 是 `/call/start` 回填的 `(project_id, task_id)`（半绑定已由
/// handler 的 `call_context()` 收敛为 `None`）。它写进通话运行上下文，供提交点
/// 落库时带上 `project_id` / `task_id`。
///
/// 失败语义：
/// - Agent 不存在 → `NotFound`；
/// - Agent 大脑装配失败 / 耳朵（ASR）未配置 → 原样上抛；
/// - 有机体未能接住 `VoiceStream` → `Conflict`。
pub async fn open_voice_ear(
    ctx: RequestContext,
    agent_id: &str,
    voice_id: &str,
    call_context: Option<(String, String)>,
) -> Result<VoiceEarHandle> {
    let fetch_options = AgentFetchOptions {
        with_tools: Some(true),
        with_skills: Some(true),
        ..Default::default()
    };
    let mut agent = crate::service::domain::hr::domain()
        .agent_manage()
        .get_agent(ctx.clone(), agent_id, fetch_options)
        .await?
        .ok_or_else(|| err!(NotFound, "Agent {agent_id} 不存在，无法建立语音通话"))?;

    // 与消费层同一口径：没有大脑且不是外部 Agent ⇒ 先装配大脑（enriched ctx 用返回的）
    let ctx = if agent.brain.is_none() && !agent.po.kind.is_external() {
        crate::service::domain::runtime::domain()
            .awakening()
            .wake_agent_brain(ctx, &mut agent)
            .await?
    } else {
        ctx
    };

    // 耳朵（ASR）按 Agent 绑定 / 全局默认选路
    let ear = crate::service::domain::senses::ear_for(ctx.clone(), agent_id).await?;

    // 通话运行上下文：`agent_id` 由入口显式给出（HTTP / WS 路径上 ctx.agent_id 恒为
    // None）；project / task 来自 `/call/start` 的回填。用户 / 组织身份原样保留。
    let mut builder = ctx.to_builder().agent_id(agent_id);
    if let Some((project_id, task_id)) = call_context {
        builder = builder.project_id(project_id).task_id(task_id);
    }
    let call_ctx = builder.build();

    OrganismHost::global()
        .voice_ear(
            agent,
            ModelCallOptions::default(),
            call_ctx,
            voice_id,
            ear.dao,
            Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        )
        .await
}
