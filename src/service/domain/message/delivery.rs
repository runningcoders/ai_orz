//! Message Delivery 具体实现

use crate::models::file::FileMeta;
use crate::models::message::Message;
use crate::models::message::MessagePo;
use crate::models::message::TaskAssignmentMessage;
use crate::models::message::ToolCallMessage;
use crate::pkg::RequestContext;
use crate::service::dal::message_channel::{CrossChannelProject, pick_cross_channel_project};
use crate::service::domain::message::MessageDomainImpl;
use crate::service::domain::message::resource_resolver;
use crate::service::domain::message::{
    DeliverMessageCommand, MessageDelivery, ReceiptKind, ReceiptTarget, ReplyTarget,
    SendTaskAssignmentCommand, SendToAgentCommand, SendToUserCommand, SendToolCallRequestCommand,
    SendToolCallResultCommand, ToolCallExecutionOutcome,
};
use std::collections::HashSet;

use common::constants::message::is_system_sender;
use common::enums::{ChannelStatus, FileType, MessageRole, MessageType};
use common::error::{Result, bail_err, err};
use serde_json::json;

use crate::enrich_ctx;

const TOOL_CALL_RESULT_INLINE_CONTENT_LIMIT: usize = 8 * 1024;

fn bounded_inline_tool_result(result: serde_json::Value) -> serde_json::Value {
    match serde_json::to_string(&result) {
        Ok(serialized) if serialized.len() <= TOOL_CALL_RESULT_INLINE_CONTENT_LIMIT => result,
        _ => json!({
            "truncated": true,
            "message": "tool result exceeded inline message limit"
        }),
    }
}

/// 生成新的消息 ID（UUIDv7 simple，无横杠：避免 Agent 把 ID 当分隔符拆开）
fn generate_id() -> String {
    common::new_id!(Message)
}

/// 解析消息最终归属上下文：显式参数优先，未填时继承调用方 `ctx`
///
/// 发送工具（`send_message` / `send_message_to_agent` / `send_task_assignment_message`）
/// 的 `project_id` / `task_id` 是可选参数：模型/调用方不填时，统一用当前唤醒上下文
/// （专注态 = 会话绑定，普通态 = 触发消息上下文）的同一对值，避免工具调用落 NULL。
///
/// 缺侧继承必须同源成对：只填了 project、但显式 project 与 `ctx` 不同项目时，
/// 不把 `ctx.task_id` 拼到别的项目下；反过来同理。空串 / 纯空白视同未填。
/// project 侧同时防御性折叠 `__default__` 查询哨兵（不依赖调用方先归一），永不落库。
pub(super) fn resolve_message_context(
    project_id: Option<&str>,
    task_id: Option<&str>,
    ctx: &RequestContext,
) -> (Option<String>, Option<String>) {
    fn non_empty(id: Option<&str>) -> Option<&str> {
        id.filter(|s| !s.trim().is_empty())
    }
    fn project(id: Option<&str>) -> Option<&str> {
        non_empty(common::constants::message::normalize_project_id(id))
    }
    let project_id = project(project_id);
    let task_id = non_empty(task_id);
    let ctx_project = project(ctx.project_id().map(String::as_str));
    let ctx_task = non_empty(ctx.task_id().map(String::as_str));
    match (project_id, task_id) {
        (Some(p), Some(t)) => (Some(p.to_string()), Some(t.to_string())),
        // 缺 task：仅当显式 project 与 ctx 同一项目时继承 ctx 的 task
        (Some(p), None) => (
            Some(p.to_string()),
            if ctx_project == Some(p) {
                ctx_task.map(str::to_string)
            } else {
                None
            },
        ),
        // 缺 project：仅当显式 task 与 ctx 同一任务时继承 ctx 的 project
        (None, Some(t)) => (
            if ctx_task == Some(t) {
                ctx_project.map(str::to_string)
            } else {
                None
            },
            Some(t.to_string()),
        ),
        (None, None) => (
            ctx_project.map(str::to_string),
            ctx_task.map(str::to_string),
        ),
    }
}

/// 消息 → SSE 推送体
///
/// 与 `MessageListItem` 字段对齐：前端把 SSE 事件体直接反序列化为
/// `MessageListItem`，缺字段会让「刚推送的消息」与历史消息行为不一致
/// （如 `root_id` 缺失导致引用块跳转失效）。
fn build_sse_payload(message: &Message) -> crate::service::dal::message_push::SsePushPayload {
    let file_meta = message.file_meta().map(|fm| {
        let name = fm
            .file_path
            .rsplit('/')
            .next()
            .unwrap_or(&fm.file_path)
            .to_string();
        common::api::message::FileMetaInfo {
            name,
            mime_type: fm.mime_type.clone(),
            size: fm.file_size,
        }
    });
    crate::service::dal::message_push::SsePushPayload {
        message_id: message.id().to_string(),
        project_id: message.project_id().map(|s| s.to_string()),
        task_id: message.task_id().map(|s| s.to_string()),
        from_id: message.from_id().to_string(),
        from_role: message.from_role() as i32,
        to_id: message.to_id().to_string(),
        to_role: message.to_role() as i32,
        message_type: message.message_type() as i32,
        status: message.status() as i32,
        content: message.content().to_string(),
        reply_to_id: message.reply_to_id().map(|s| s.to_string()),
        root_id: message.root_id().map(|s| s.to_string()),
        created_at: message.created_at(),
        file_type: message.file_type().map(|ft| ft as i32),
        file_meta,
    }
}

/// 站内实时上屏：把一条**已落库**的消息推送给它的「受众」
///
/// 受众 = 消息的归属用户（`root_user_id`），不是收件人。原因是**推送面必须与
/// 展示面对齐**：`list_messages` 按 project / task 过滤，项目里 Agent 之间的
/// 横向交流、任务知会、工具调用都会出现在列表里（前端还专门给了 `.message-bystander`
/// 旁观样式），但它们的 `to_role` 是 Agent/System，走不到 `deliver_message` ——
/// 于是用户只能刷新才看得到，症状是「不推、刷新才有」。
///
/// ⚠️ **只走 SSE，绝不复用 `deliver_message`**：后者会同时往飞书/微信等外部渠道
/// 投递，把 Agent 之间的内部对话同步到用户的聊天软件里，属于事故级泄露。
///
/// 收件人本身就是用户时直接跳过（`0`）：那条路径由
/// `handle_user_message → deliver_message` 负责，重复推同一个 `message_id`
/// 只会让前端未读角标重复计数。
///
/// 发件人是用户时同样跳过（`0`）：那是**用户自己的动作**，前端有乐观气泡
/// （且带真实 `message_id`），网页端跨标签页靠 5s 增量轮询补齐；渠道入站
/// （飞书/微信）另由 `producer::message_channel` 在投递时**立即**推一次，
/// `deliver_message` 走同一个 SSE 出口，这里再推就是同一事件送两遍。
/// 结论：本函数只负责「用户不直接参与」的旁观消息（Agent↔Agent、任务知会、
/// 工具调用），这也是 `deliver_message` 覆盖不到的那一类。
pub async fn push_message_to_audience(ctx: &RequestContext, message: &Message) -> usize {
    if message.to_role() == MessageRole::User || message.from_role() == MessageRole::User {
        return 0;
    }
    let audience = message.po.root_user_id.trim();
    if audience.is_empty() {
        // A2A / 系统内部消息没有归属用户，没有可推送的目标
        return 0;
    }
    let payload = build_sse_payload(message);
    match crate::service::dal::message_push::dal()
        .push_to_sse(ctx.clone(), audience, &payload)
        .await
    {
        Ok(result) => result.delivered_count,
        Err(e) => {
            // 推送是展示增强，失败不能影响消息消费（消息已在库里，刷新仍可见）
            log_warn!(
                ctx,
                "message_delivery",
                message_id = %message.po.id,
                user_id = %audience,
                error = ?e,
                "推送受众 SSE 失败"
            );
            0
        }
    }
}

impl MessageDomainImpl {
    /// 出站群目标解析：来源群优先，项目绑定群兜底
    ///
    /// 返回 `(channel_id, chat_id)`：群会话记录的 `channel_id` 是当初入站命中的
    /// bot 渠道，出站必须复用它定向投递（否则按用户全部渠道广播，飞书 chat_id
    /// 会被微信等渠道误用）。`chat_id` 交给 DAO 走群直发端点。
    ///
    /// ⚠️ 渠道 Agent 归属门闩：绑定群所属渠道若绑了 Agent X，只有 X 产出的消息
    /// 才能借这个渠道发出（`sender_agent_id` 与渠道 `agent_id` 必须一致）。
    /// 不一致即返回 `None`：主链路降级私聊兜底（DAO 侧 agent 过滤会挡掉不匹配
    /// 的专属渠道），投影则直接跳过。渠道未绑 Agent 视为通用渠道，维持原行为。
    ///
    /// 只认 `chat_type=group` 的绑定（项目语义是「群」，私聊会话不参与）。
    /// 查询失败只 `log_warn!`，继续尝试下一级目标，不阻断出站主流程。
    /// layer2 与 layer3 共用同一份按 `chat_id` 查到的绑定行（只查一次）。
    ///
    /// 1. `has_reply_source`：引用回复已由 `reply_target` 确定落点，不另选群；
    /// 2. `source_chat_id`（消息自带 / 沿消息链继承的群上下文）：按 `chat_id` 反查
    ///    会话绑定，挑出当前发送 Agent 自己的活跃群渠道，群直发回原群；
    /// 3. `project_id` 缺失时做**跨渠道项目派生**（读时派生，不回写）：按 `chat_id`
    ///    反查该群的全部绑定行，非空 `project_id` 去重后恰好 1 个才采信（≥2 个不同
    ///    → 歧义放弃、0 个 → 不填、查询失败 → 不填），得到候选项目后仍照走下一层的
    ///    项目绑群 + 门闩，不因是派生值就放宽校验；
    /// 4. `project_id` 绑定群：应用内发起、无群上下文时的兜底；逐候选找第一个
    ///    「活跃且 Agent 归属匹配」的群，不匹配就继续看下一条（不再 first-match 放弃）；
    /// 5. 都无可用群目标时返回 `None`：主链路降级私聊兜底，投影直接跳过。
    ///
    /// 两路都守「渠道绑定 Agent 与消息产出方一致」门闩，绝不借别人 bot 发言。
    async fn resolve_outbound_group_target(
        &self,
        ctx: RequestContext,
        source_chat_id: Option<&str>,
        project_id: Option<&str>,
        has_reply_source: bool,
        sender_agent_id: Option<&str>,
    ) -> Option<(String, String)> {
        if has_reply_source {
            return None;
        }
        // 按 chat_id 查会话绑定只查一次：layer2（来源群）与 L3（跨渠道项目派生）的
        // 查询参数此前完全相同（channel_type=None、tenant_key=None、
        // org=ctx.organization_id()），共用同一份 bindings。
        // - source_chat_id 为 None / 空 → 两者都不查（保持原样）；
        // - 查询 Err → 这里 log_warn 一次并当 None：layer2 不命中 → L3 不填 →
        //   走下方 project_id 分支。旧实现在 L3 会再查一次「碰运气」，复用完这次
        //   重试消失（明知的、可接受的收敛）。
        let chat_id = source_chat_id.filter(|id| !id.is_empty());
        let chat_bindings = match chat_id {
            Some(chat_id) => match self
                .message_channel_dal
                .list_conversations_by_chat_id(
                    ctx.clone(),
                    chat_id,
                    None,
                    None,
                    ctx.organization_id().map(String::as_str),
                )
                .await
            {
                Ok(bindings) => Some(bindings),
                Err(e) => {
                    log_warn!(
                        ctx,
                        "resolve_outbound_group_target",
                        error = ?e,
                        "按 chat_id 查询会话绑定失败：来源群与跨渠道项目派生均不命中"
                    );
                    None
                }
            },
            None => None,
        };
        // 来源群优先：群聊协作由入站群上下文驱动，不再依赖手动绑项目。
        // 同群多 app 各有一条会话绑定，按渠道归属挑出本 Agent 的 bot。
        if let Some(bindings) = chat_bindings.as_deref() {
            for target in bindings {
                if target.chat_type() != "group" || target.chat_id().is_empty() {
                    continue;
                }
                let channel_id = target.channel_id();
                let channel = match self
                    .message_channel_dal
                    .get_channel(ctx.clone(), channel_id)
                    .await
                {
                    Ok(Some(channel)) => channel,
                    _ => continue,
                };
                if channel.status() != ChannelStatus::Active
                    || channel
                        .agent_id()
                        .is_some_and(|a| Some(a) != sender_agent_id)
                {
                    continue;
                }
                return Some((channel_id.to_string(), target.chat_id().to_string()));
            }
        }
        // 跨渠道项目派生（读时派生，不回写）：消息/上下文没带 project_id 时，
        // 用来源 chat_id 反查该群的全部绑定行（复用上方同一份 bindings，不再二次查询）
        // ——非空 project_id 去重后恰好 1 个才采信；≥2 个不同 → 歧义放弃，0 个 /
        // 查询失败 → 不填，沿用下方「无项目 → 降级私聊」。出站消息没有 tenant_key
        // （传 None）、channel_type 未知（传 None），靠 DAO 侧 JOIN 渠道表的
        // org_id + Active 约束收窄到本组织的活跃渠道。
        let project_id = match project_id.filter(|id| !id.is_empty()) {
            Some(id) => Some(id.to_string()),
            None => {
                // chat_id 为空 → 无派生依据；chat_bindings 为 None（查询失败）→ 不填。
                let chat_id = chat_id?;
                let bindings = chat_bindings.as_deref()?;
                match pick_cross_channel_project(bindings.iter().map(|b| b.project_id())) {
                    CrossChannelProject::Unique(id) => {
                        log_info!(
                            ctx,
                            "resolve_outbound_group_target",
                            "跨渠道项目派生采信: chat_id={} project_id={}",
                            chat_id,
                            id
                        );
                        Some(id)
                    }
                    CrossChannelProject::Ambiguous(candidates) => {
                        log_warn!(
                            ctx,
                            "resolve_outbound_group_target",
                            "跨渠道项目派生歧义，不填: chat_id={} candidates={:?}",
                            chat_id,
                            candidates
                        );
                        None
                    }
                    CrossChannelProject::None => None,
                }
            }
        };
        let project_id = project_id.as_deref()?;
        let groups = match self
            .message_channel_dal
            .list_project_group_conversations(ctx.clone(), project_id)
            .await
        {
            Ok(groups) => groups,
            Err(e) => {
                log_warn!(ctx, "resolve_outbound_group_target", error = ?e, "查询项目绑定群失败，出站降级为私聊");
                return None;
            }
        };
        // 项目绑群：逐候选找第一个「活跃 + Agent 归属匹配」的绑定群，不匹配就继续
        // 看下一条（旧实现 find 取首条后一次性 get_channel，首条停用 / 绑别的 Agent
        // 就直接放弃本层）。
        //
        // 归属门闩：专属 bot 渠道只发自己 Agent 产出的消息。会话由入站写入时渠道
        // 必然存在；查不到或查询失败一律跳过该候选——放行后两条链路都走
        // deliver_to_channels（按 channel_id 定向，无 agent 过滤），查询异常
        // 绝不能成为借别人 bot 发言的越权口子。agent 不匹配的候选绝不选中。
        for target in groups {
            if target.chat_type() != "group" || target.chat_id().is_empty() {
                continue;
            }
            let channel_id = target.channel_id().to_string();
            match self
                .message_channel_dal
                .get_channel(ctx.clone(), &channel_id)
                .await
            {
                Ok(Some(channel)) => {
                    if channel.status() != ChannelStatus::Active {
                        log_info!(
                            ctx,
                            "resolve_outbound_group_target",
                            "绑定群渠道 {} 已停用，跳过该候选",
                            channel_id
                        );
                        continue;
                    }
                    if let Some(bound_agent) = channel.agent_id()
                        && Some(bound_agent) != sender_agent_id
                    {
                        log_warn!(
                            ctx,
                            "resolve_outbound_group_target",
                            "渠道绑定 Agent 与消息产出方不一致，跳过群直发: channel={} bound={} sender={:?}",
                            channel_id,
                            bound_agent,
                            sender_agent_id
                        );
                        continue;
                    }
                    return Some((channel_id, target.chat_id().to_string()));
                }
                Ok(None) => {
                    log_warn!(
                        ctx,
                        "resolve_outbound_group_target",
                        "绑定群渠道 {} 已不存在，跳过该候选",
                        channel_id
                    );
                    continue;
                }
                Err(e) => {
                    log_warn!(
                        ctx,
                        "resolve_outbound_group_target",
                        error = ?e,
                        "查询绑定群渠道失败，跳过该候选，不借专属渠道放行"
                    );
                    continue;
                }
            }
        }

        None
    }

    /// 出站私聊定向（S5）：sender ↔ user 的 P2P 会话绑定直发
    ///
    /// 只在主链路「无群目标 + 无引用回复」时被调用（见 `deliver_message`）：有群目标
    /// 必须仍走群、有引用回复已定落点，都不另选目标。命中返回 `(channel_id, chat_id)`
    /// —— 与群目标同形态，交给 `deliver_external_channels` 回写 outbound 的 `chat_id`
    /// 后走 `deliver_to_channels` 单渠道直发；未命中返回 `None`，主链路回落
    /// `deliver_message` 原私聊兜底。
    ///
    /// 绑定载体是会话行（`message_channel_conversations.user_id` + `chat_type='p2p'`），
    /// 不是 `config.lark_open_id`：定向结果取那条 p2p 会话的 `external_chat_id`。
    ///
    /// 门闩（照 `resolve_outbound_group_target` 同款，绝不借别人 bot 发言）：
    /// - `sender_agent_id` 为 `None`（from_role 非 Agent）→ 不进定向层，直接 `None`；
    /// - `channel.status() != Active` → 跳过；`get_channel` 查不到 / 查询失败 →
    ///   跳过（fail-closed）；
    /// - `channel.agent_id() != Some(sender_agent_id)` → 跳过；
    /// - `channel.scope_project()` 非空且不等于消息 `project_id`（同 `deliver_message`
    ///   的 scope 过滤口径）→ 跳过，不放宽渠道放行；
    /// - `chat_id` 为空 → 跳过。
    ///
    /// 候选按 `updated_at DESC, id DESC`（DAO 侧排序）逐条过门闩，取第一条通过的。
    async fn resolve_outbound_p2p_target(
        &self,
        ctx: RequestContext,
        target_user_id: &str,
        message_project_id: Option<&str>,
        sender_agent_id: Option<&str>,
    ) -> Option<(String, String)> {
        let sender = sender_agent_id?;
        let bindings = match self
            .message_channel_dal
            .list_p2p_conversations_by_user(
                ctx.clone(),
                target_user_id,
                ctx.organization_id().map(String::as_str),
            )
            .await
        {
            Ok(bindings) => bindings,
            Err(e) => {
                log_warn!(
                    ctx,
                    "resolve_outbound_p2p_target",
                    error = ?e,
                    "按 user_id 查询 p2p 会话绑定失败，出站定向回落私聊兜底"
                );
                return None;
            }
        };
        for target in bindings {
            if target.chat_type() != "p2p" || target.chat_id().is_empty() {
                continue;
            }
            let channel_id = target.channel_id().to_string();
            let channel = match self
                .message_channel_dal
                .get_channel(ctx.clone(), &channel_id)
                .await
            {
                Ok(Some(channel)) => channel,
                Ok(None) => {
                    log_warn!(
                        ctx,
                        "resolve_outbound_p2p_target",
                        "p2p 会话渠道 {} 已不存在，跳过该候选",
                        channel_id
                    );
                    continue;
                }
                Err(e) => {
                    log_warn!(
                        ctx,
                        "resolve_outbound_p2p_target",
                        error = ?e,
                        "查询 p2p 会话渠道失败，跳过该候选，不借专属渠道放行"
                    );
                    continue;
                }
            };
            if channel.status() != ChannelStatus::Active {
                log_info!(
                    ctx,
                    "resolve_outbound_p2p_target",
                    "p2p 会话渠道 {} 已停用，跳过该候选",
                    channel_id
                );
                continue;
            }
            if channel.agent_id() != Some(sender) {
                log_warn!(
                    ctx,
                    "resolve_outbound_p2p_target",
                    "p2p 会话渠道绑定 Agent 与消息产出方不一致，跳过该候选: channel={} bound={:?} sender={}",
                    channel_id,
                    channel.agent_id(),
                    sender
                );
                continue;
            }
            let scope_ok = match channel.scope_project() {
                Some(scope_project) => message_project_id == Some(scope_project),
                None => true,
            };
            if !scope_ok {
                log_info!(
                    ctx,
                    "resolve_outbound_p2p_target",
                    "p2p 会话渠道 {} 的 scope_project 与消息项目不匹配，跳过该候选",
                    channel_id
                );
                continue;
            }
            return Some((channel_id, target.chat_id().to_string()));
        }
        None
    }

    /// 收件人「角色 ⟷ ID」一致性门闩
    ///
    /// 背景：`to_role` 由本模块**硬编码**（`send_to_user` 恒 `User`、`send_to_agent` 恒
    /// `Agent`），因此「角色与 ID 实指同一类实体」这条不变量只能在这里守。一旦破防，
    /// 消息会落成 `to_role=User + to_id=<Agent>` 这种错配行：消费端按角色分流到
    /// 「投递给用户」分支 → 找不到该用户的任何渠道 → `All delivery channels failed`
    /// → 重试 8 次后 `DISCARDED`。**工具调用本身返回 Completed，失败只写 ERROR 日志**，
    /// 属于典型的「静默丢失」。
    ///
    /// 这里的错误文案不是给人看的，而是**回灌给模型**的：工具错误的 message 原样进入
    /// tool result（见 `consumer::message::tool_error_message`），所以文案要直接点名
    /// 「该改用哪个工具」，这是修正 Agent 认知的唯一时机。
    ///
    /// 只拦**跨类型碰撞**，刻意**不做存在性校验**：
    /// - 调用方遍布框架内部（渠道入站、任务调度、A2A 回传）与测试夹具，存在 `system`
    ///   这类合成 ID，联邦/外部 Agent 也未必有本地行；
    /// - 「ID 是否真实存在」的判定归各投递链路自身，这里只负责「角色与 ID 明显不符」。
    async fn ensure_recipient_role(
        &self,
        ctx: &RequestContext,
        id: &str,
        expected: MessageRole,
    ) -> Result<()> {
        match expected {
            MessageRole::User => {
                if let Some(agent) = self.agent_dal.find_by_id(ctx.clone(), id).await? {
                    bail_err!(
                        InvalidRequest,
                        "收件人 ID「{}」是 Agent「{}」，不是用户：send_message 只能发给用户。\
                         跨 Agent 协作/知会请改用 send_message_to_agent（to_agent_id=\"{}\"）；\
                         派发任务用 send_task_assignment_message。",
                        id,
                        agent.po.name,
                        id
                    );
                }
            }
            MessageRole::Agent => {
                if let Some(user) = self.user_dal.find_by_id(ctx.clone(), id).await? {
                    let name = if user.display_name.is_empty() {
                        user.username.clone()
                    } else {
                        user.display_name.clone()
                    };
                    bail_err!(
                        InvalidRequest,
                        "收件人 ID「{}」是用户「{}」，不是 Agent：\
                         send_message_to_agent / send_task_assignment_message 只能发给 Agent。\
                         给用户发消息请改用 send_message（to_user_id=\"{}\"）。",
                        id,
                        name,
                        id
                    );
                }
            }
            // System 收件人无对应实体表（如 send_tool_call_request 的执行器），不校验
            MessageRole::System => {}
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl MessageDelivery for MessageDomainImpl {
    async fn resolve_role_by_id(&self, ctx: RequestContext, id: &str) -> Result<MessageRole> {
        if id.is_empty() || is_system_sender(id) {
            return Ok(MessageRole::System);
        }
        if self.user_dal.find_by_id(ctx.clone(), id).await?.is_some() {
            return Ok(MessageRole::User);
        }
        if self.agent_dal.find_by_id(ctx, id).await?.is_some() {
            return Ok(MessageRole::Agent);
        }
        // 历史调用方传的多是真实 Agent ID；脏 ID 回退 Agent 不打断消息链路
        Ok(MessageRole::Agent)
    }

    async fn send_to_agent(
        &self,
        ctx: RequestContext,
        cmd: SendToAgentCommand<'_>,
    ) -> Result<Message> {
        // 收件人角色门闩：把用户 ID 当 to_agent_id 传（反向误用）同样会产生
        // `to_role=Agent + to_id=<用户>` 的死信，且永远不会有人被唤醒。先拦。
        self.ensure_recipient_role(&ctx, cmd.to_agent_id, MessageRole::Agent)
            .await?;

        // 入站幂等吸收：同一外部消息会按接收者各落一份副本（external_key 相同、
        // to_id 不同，如飞书群里同时 @ 多个 Agent），去重必须带接收者维度：
        // (external_key, to_agent_id) 已存在 → 该外部消息已投递给这个 Agent
        // （游标回退 / 服务端重推 / 事件重投后的重复拉取），返回既有消息避免重复
        // 投递；不同接收者互不影响，各自落库并唤醒各自的 Agent。
        // 先查后插存在 TOCTOU 窗口，但 AOP 队列按 event_id 在途去重已挡掉绝大多数
        // 并发路径，残余窗口与「单实例」威胁模型匹配（email 适配层同款模式）。
        // 查重失败上抛：宁可重复投递也不静默丢消息。
        if let Some(external_key) = cmd
            .external
            .external_key
            .as_deref()
            .filter(|k| !k.is_empty())
            && let Some(existing_id) = self
                .message_dal
                .find_id_by_external_key_for_recipient(ctx.clone(), external_key, cmd.to_agent_id)
                .await?
        {
            log_info!(
                &ctx,
                "message_delivery",
                "duplicate external message skipped: external_key={} to_agent_id={} existing_id={}",
                external_key,
                cmd.to_agent_id,
                existing_id
            );
            if let Some(existing) = self
                .message_dal
                .find_by_id(ctx.clone(), &existing_id)
                .await?
            {
                return Ok(existing);
            }
        }

        let (project_id, task_id) = resolve_message_context(cmd.project_id, cmd.task_id, &ctx);

        // 先生成消息 ID：正文（含附件引用）就是这一条，不再有旁路附件消息
        let root_msg_id = generate_id();

        // root_id 继承：如果有 reply_to_id，查询父消息的 root_id 作为链根；
        // 否则当前消息自身为链根。修复：之前 root_id 始终为自身 ID，多轮对话
        // 每条消息都是独立 root，无法按 root_id 拉取完整对话链
        //
        // fallback 策略：若父消息 root_id 为 None（历史遗留数据），用父消息 ID
        // 作为链根而非当前消息 ID，使后续回复都能归到父消息下（父消息自身
        // root_id 仍为 None 但不影响新消息分组）
        // 同一次父消息查询顺带继承话题 ID 与群会话 ID：入站话题/群消息的 thread_id/
        // chat_id 由 `cmd` 直接带入；链式回复（无事件字段）回退继承父消息。
        // 无 reply_to_id 但 ctx 带 trigger_message_id 时，链根 / 群上下文从本轮入口
        // 消息继承（见 resolve_chain_and_group_context）。
        let (chain_root_id, inherited_thread_id, inherited_chat_id) = self
            .resolve_chain_and_group_context(&ctx, cmd.reply_to_id, &root_msg_id)
            .await;

        // 附件不再生成独立消息：正文里的 `[文件名](attachment:{id})` 引用是唯一
        // 事实源，展示与唤醒都从正文解析（将来真要反查关联用关系表，不落专用列）。
        //
        // 拼装发生在**请求侧**：站内发送由前端把引用写进 `content`，渠道入站由
        // `producer::message_channel` 在适配层完成「附件 → 协议引用」转换，两者共用
        // `common::markdown_protocol` 的拼装口。本层不改写请求侧已拼好的正文，只做：
        // ① 对 `attachment_ids` 声明的附件做归属校验（客户端可伪造正文引用，显式
        //    声明清单才是可信边界），并把「只声明、没写进正文」的 id 兜底补成引用——
        //    兼容只传数组的 LLM 工具调用 / 老客户端，避免附件静默丢失；
        // ② 把正文含资源引用的 Text 归一为 Mixed（幂等收口，handler / producer
        //    不必各判一次；AgentNotify 等语义类型保持不升级）。
        let mut content = cmd.content.to_string();
        let mut message_type = cmd.message_type;
        // 语音消息特化（Audio）：与微信同口径 —— 一条语音消息只能有一个语音附件。
        // handler 按 voice_message 置类型，这里守最终契约，防止工具调用 / 老客户端 /
        // 伪造请求绕过 UI 携带多个附件或非音频附件。
        let is_audio_message = message_type == MessageType::Audio;
        if is_audio_message {
            let Some(att_ids) = cmd.attachment_ids.filter(|ids| !ids.is_empty()) else {
                bail_err!(InvalidRequest, "语音消息必须且只能包含一个语音附件");
            };
            if att_ids.len() != 1 {
                bail_err!(
                    InvalidRequest,
                    "语音消息只能包含一个语音附件（收到 {} 个）",
                    att_ids.len()
                );
            }
        }
        if let Some(att_ids) = cmd.attachment_ids.filter(|ids| !ids.is_empty()) {
            // 请求侧已经写进正文的引用不重复拼装，展示名也以请求侧为准（用户可能
            // 主动改名 / 在光标位置插入引用，投递域无权重排）。
            let mut already_referenced: HashSet<String> =
                common::markdown_protocol::extract_refs(&content)
                    .into_iter()
                    .filter(|(r, _)| r.scheme == "attachment")
                    .map(|(r, _)| r.id)
                    .collect();
            let mut missing = Vec::new();
            for att_id in att_ids {
                let attachment = self
                    .attachment_dal
                    .get_by_id(ctx.clone(), att_id)
                    .await?
                    .ok_or_else(|| err!(ResourceNotFound, "Attachment {} not found", att_id))?;

                if is_audio_message && attachment.po.file_type != FileType::Audio {
                    bail_err!(InvalidRequest, "语音消息的附件必须是音频文件");
                }

                // 校验归属：声明的附件必须属于当前用户
                if !cmd.from_id.is_empty()
                    && attachment.po.root_user_id != cmd.from_id
                    && ctx.uid() != attachment.po.root_user_id
                {
                    bail_err!(InvalidRequest, "Attachment {} 不属于当前用户", att_id);
                }

                // 正文已写过的引用、以及本次循环已补过的重复声明，都不再补拼
                // （`insert` 返回 false 表示 id 已在集合里）。
                if !already_referenced.insert(att_id.clone()) {
                    continue;
                }
                // 兜底展示名用原始文件名：模型据此判断附件内容，前端非图片附件也
                // 据此出链接。空名兜底「附件」，避免 `[](attachment:id)` 空链接。
                let name = attachment.po.original_name.trim();
                let name = if name.is_empty() { "附件" } else { name };
                missing.push(common::markdown_protocol::format_ref(
                    &common::markdown_protocol::ProtocolRef::attachment(att_id),
                    name,
                ));
            }
            content = common::markdown_protocol::append_refs(&content, &missing);
        }
        // 语音消息正文必须且只能包含一个音频附件引用（缺引用时上面已兜底补 1 个；
        // 正文自带其它/重复附件引用仍按多附件拒绝，避免「声明 1 个、正文嵌 2 个」）
        if is_audio_message {
            let attachment_ref_count = common::markdown_protocol::extract_refs(&content)
                .into_iter()
                .filter(|(r, _)| r.scheme == "attachment")
                .count();
            if attachment_ref_count != 1 {
                bail_err!(
                    InvalidRequest,
                    "语音消息正文只能包含一个音频附件引用（收到 {} 个）",
                    attachment_ref_count
                );
            }
        }
        // Mixed 归一：正文含 attachment / artifact 引用即混排（mention 族不算）。
        // 只升级 Text —— 知会语义（AgentNotify，防协作乒乓）与结构化通知类型由
        // 调用方决定，不能被这里覆盖；语音消息（Audio）更不升级：它是带转写文字与
        // 音频引用的独立消息类型，播放交互与混排正文不同（`Mixed` 只留给真正混排）。
        if message_type == MessageType::Text
            && resource_resolver::content_has_resource_refs(&content)
        {
            message_type = MessageType::Mixed;
        }

        // 2. 落库：一条消息，正文即请求侧拼好的混排协议文本
        let mut po = MessagePo::new(
            root_msg_id.clone(),
            project_id.clone(),
            task_id,
            cmd.from_id.to_string(),
            cmd.to_agent_id.to_string(),
            cmd.from_role,
            MessageRole::Agent,
            message_type,
            content,
            None,
            FileMeta::default(),
            cmd.reply_to_id.map(|s| s.to_string()),
            Some(chain_root_id.clone()),
            ctx.organization_id().cloned(),
            cmd.from_id.to_string(),
        );
        // 外部渠道消息键（渠道入站消息才有，供跨渠道消息链反查）
        po.external_key = cmd.external.external_key.clone();
        // 所属用户（三身份之一）：用户发来的消息归属发送者本人；Agent 发给
        // Agent 时归属由上下文携带（入口消息的 root_user_id 已还原进 ctx）。
        po.root_user_id = sender_root_user_id(&ctx, cmd.from_role, cmd.from_id);
        // 外部渠道话题键：优先用入站事件携带的 thread_id；链式回复回退继承父消息话题
        po.thread_id = cmd.external.thread_id.clone().or(inherited_thread_id);
        // 外部渠道会话键（群聊/私聊均有）：入站事件直接带入；链式回复回退继承父消息
        po.chat_id = cmd.external.chat_id.clone().or(inherited_chat_id);
        // 平台侧 @ 提及原始信息存档（无提及为空数组；JSON 存储细节由 PO 封装）
        po.set_external_mentions(cmd.external.external_mentions.clone());

        let message = Message::from_po(po);
        let ctx = enrich_ctx!(&ctx, &message);
        self.message_dal.save_message(ctx.clone(), &message).await?;

        // Agent→Agent 群投影统一收口在 send_to_agent：无论来自自动回发、收口知会，
        // 还是「Send Message to Agent」工具主动发消息，只要有来源群 / 项目绑定群
        // 就投到群里（飞书无法 bot 私聊）。投影失败只告警，不阻断已落库的站内消息。
        if cmd.from_role == MessageRole::Agent {
            match self
                .deliver_projection(ctx.clone(), &message, cmd.from_id, project_id.as_deref())
                .await
            {
                Ok(result) if result.success == 0 => {
                    // 无群上下文（应用内 A→B，无来源群且项目未绑群）是预期路径，/info 留痕即可
                    log_info!(
                        &ctx,
                        "agent_group_projection",
                        "group projection skipped: message={} from_agent={} project={:?} chat_id={:?}",
                        message.po.id,
                        cmd.from_id,
                        project_id,
                        message.po.chat_id
                    );
                }
                Err(e) => {
                    log_warn!(
                        ctx,
                        "agent_group_projection",
                        message_id = %message.po.id,
                        from_agent_id = %cmd.from_id,
                        error = ?e,
                        "Agent 协作消息群投影失败（不阻塞主链路）"
                    );
                }
                _ => {}
            }
        }

        Ok(message)
    }

    async fn send_to_user(
        &self,
        ctx: RequestContext,
        cmd: SendToUserCommand<'_>,
    ) -> Result<Message> {
        self.send_to_user_with_type(ctx, cmd, MessageType::Text)
            .await
    }

    async fn send_to_user_with_type(
        &self,
        ctx: RequestContext,
        cmd: SendToUserCommand<'_>,
        message_type: MessageType,
    ) -> Result<Message> {
        // 收件人角色门闩：`to_role` 在此硬编码为 User，而 Agent 常把自己同伴的 ID
        // 当 `to_user_id` 传进来 → 必产生投递必失败的死信。这里直接报错并给出正确工具。
        self.ensure_recipient_role(&ctx, cmd.to_user_id, MessageRole::User)
            .await?;

        let id = generate_id();
        let (project_id, task_id) = resolve_message_context(cmd.project_id, cmd.task_id, &ctx);

        // 查一次父消息，同时继承消息链根（root_id）、话题 ID（thread_id）与
        // 群会话 ID（chat_id）：
        // - root_id：父消息的 root_id 作为链根；无 reply_to_id 时从 trigger 继承，
        //   父消息缺失且无 trigger → 自身为链根
        // - thread_id：父消息话题 ID（渠道入站话题消息才有），供出站话题内回复
        // - chat_id：父消息群会话 ID（渠道入站群消息才有），供出站按群直发
        // fallback：若父消息 root_id 为 None（历史遗留数据），用父消息 ID 作为链根
        let (root_id, inherited_thread_id, inherited_chat_id) = self
            .resolve_chain_and_group_context(&ctx, cmd.reply_to_id, &id)
            .await;

        // 兜底：命令里没有 from_role 字段（只有 from_agent_id），角色未知，
        // 由 domain 按 ID 推导。system 哨兵 / 用户 / Agent 都能落对，不能写死 Agent。
        // 对照 send_to_agent：那条命令上层已传角色，本域信任、不覆盖。
        let from_role = self
            .resolve_role_by_id(ctx.clone(), cmd.from_agent_id)
            .await?;
        let mut po = MessagePo::new(
            id.clone(),
            project_id,
            task_id,
            cmd.from_agent_id.to_string(),
            cmd.to_user_id.to_string(),
            from_role,
            MessageRole::User,
            message_type,
            cmd.content.to_string(),
            None,
            Default::default(),
            cmd.reply_to_id.map(|s| s.to_string()),
            Some(root_id),
            ctx.organization_id().cloned(),
            cmd.from_agent_id.to_string(),
        );
        // 出站消息继承父消息话题 ID，供后续话题内回复与消息链分组
        po.thread_id = inherited_thread_id;
        // 出站消息继承父消息群会话 ID，供出站时按群回复/直发
        po.chat_id = inherited_chat_id;
        // 所属用户 = 收件用户：Agent 给用户发消息时，这条消息归属收到的那个用户。
        po.root_user_id = cmd.to_user_id.to_string();

        let message = Message::from_po(po);
        let ctx = enrich_ctx!(&ctx, &message);
        self.message_dal.save_message(ctx.clone(), &message).await?;

        Ok(message)
    }

    async fn send_tool_call_request(
        &self,
        ctx: RequestContext,
        cmd: SendToolCallRequestCommand<'_>,
    ) -> Result<Message> {
        let id = generate_id();
        let (project_id, task_id) = resolve_message_context(cmd.project_id, cmd.task_id, &ctx);

        // 链根与群上下文：与 send_to_agent / send_to_user 同口径——有 reply_to 继承父
        // 消息，没有时从本轮入口消息（ctx.trigger_message_id）继承链根。此前 root_id
        // 恒为自身，Async 工具调用落成一条独立新链，回执（ToolCallResult）与之后被
        // 唤醒的 Agent 发出的消息全部跟着脱链。
        let (chain_root_id, inherited_thread_id, inherited_chat_id) = self
            .resolve_chain_and_group_context(&ctx, cmd.reply_to_id, &id)
            .await;

        let mut payload = ToolCallMessage::new_request(
            cmd.request_id.to_string(),
            cmd.tool_id.to_string(),
            cmd.tool_name.to_string(),
            project_id,
            task_id,
            cmd.from_agent_id.to_string(),
            cmd.to_executor_id.to_string(),
            cmd.reply_to_id.map(|s| s.to_string()),
            cmd.args,
        );
        // 填充 ctx 字段，供 consumer 异步路径重建 ctx
        // 修复：之前 from_role=Agent 时 user_id 不设置，log_id/model_* 全部丢失
        payload.from_log_id = Some(ctx.log_id.clone());
        payload.from_user_id = ctx.user_id().cloned();
        payload.from_model_provider_id = ctx.model_provider_id().cloned();
        payload.from_model_name = ctx.model_name().cloned();

        let content = serde_json::to_string(&payload)
            .map_err(|e| err!(Internal, "failed to serialize tool call request").with_source(e))?;

        let mut po = MessagePo::new(
            id.clone(),
            payload.project_id.clone(),
            payload.task_id.clone(),
            payload.from_id.clone(),
            payload.to_id.clone(),
            MessageRole::Agent,
            MessageRole::System,
            MessageType::ToolCallRequest,
            content,
            None,
            Default::default(),
            payload.reply_to_id.clone(),
            Some(chain_root_id), // root_id：沿 reply_to / trigger 继承（不再恒为自身）
            ctx.organization_id().cloned(),
            payload.from_id.clone(),
        );
        // 工具调用是 Agent 的内部动作：归属仍是它正在服务的用户。
        po.root_user_id = ctx.user_id().cloned().unwrap_or_default();
        // 话题 / 群会话沿父消息或入口消息继承（与 root_id 同一份来源）
        po.thread_id = inherited_thread_id;
        po.chat_id = inherited_chat_id;

        let message = Message::from_po(po);
        let ctx = enrich_ctx!(&ctx, &message);
        self.message_dal.save_message(ctx.clone(), &message).await?;

        Ok(message)
    }

    async fn send_tool_call_result(
        &self,
        ctx: RequestContext,
        cmd: SendToolCallResultCommand<'_>,
    ) -> Result<Message> {
        if cmd.request_message.po.message_type != MessageType::ToolCallRequest {
            bail_err!(InvalidRequest, "request_message must be ToolCallRequest");
        }

        let request: ToolCallMessage = serde_json::from_str(&cmd.request_message.po.content)
            .map_err(|e| {
                err!(InvalidRequest, "invalid tool call request message").with_source(e)
            })?;

        let (mut result_payload, trace_ref) = match cmd.outcome {
            ToolCallExecutionOutcome::Success {
                result,
                result_file_meta,
                trace_ref,
            } => (
                request.new_success_result(bounded_inline_tool_result(result), result_file_meta),
                trace_ref,
            ),
            ToolCallExecutionOutcome::Failure {
                error_message,
                trace_ref,
            } => (request.new_error_result(error_message), trace_ref),
        };
        if let Some(trace_ref) = trace_ref {
            result_payload.trace_ref = Some(trace_ref);
        }

        let content = serde_json::to_string(&result_payload)
            .map_err(|e| err!(Internal, "failed to serialize tool call result").with_source(e))?;

        let id = generate_id();
        let mut po = MessagePo::new(
            id.clone(),
            result_payload.project_id.clone(),
            result_payload.task_id.clone(),
            result_payload.from_id.clone(),
            result_payload.to_id.clone(),
            MessageRole::System,
            MessageRole::Agent,
            MessageType::ToolCallResult,
            content,
            None,
            Default::default(),
            Some(cmd.request_message.id().to_string()),
            cmd.request_message.po.root_id.clone().or(Some(id)),
            cmd.request_message.po.organization_id.clone(),
            result_payload.from_id.clone(),
        );
        // 归属沿请求消息继承（请求已按当轮 ctx 落定），再回落当轮 ctx。
        po.root_user_id = if cmd.request_message.po.root_user_id.is_empty() {
            ctx.user_id().cloned().unwrap_or_default()
        } else {
            cmd.request_message.po.root_user_id.clone()
        };

        let message = Message::from_po(po);
        let ctx = enrich_ctx!(&ctx, &message);
        self.message_dal.save_message(ctx.clone(), &message).await?;

        Ok(message)
    }

    async fn send_task_assignment(
        &self,
        ctx: RequestContext,
        cmd: SendTaskAssignmentCommand<'_>,
    ) -> Result<Message> {
        // 收件人角色门闩：任务分配的目标必须是 Agent（to_role 在此硬编码为 Agent）
        self.ensure_recipient_role(&ctx, cmd.to_agent_id, MessageRole::Agent)
            .await?;

        let id = generate_id();
        // 派单的 task_id 是「被派发的任务」（payload 字段），不是上下文；
        // 这里只有 project_id 可继承 ctx，缺失/空串时回退调用方上下文。
        let project_id = resolve_message_context(cmd.project_id, None, &ctx).0;

        let payload = TaskAssignmentMessage::new(
            cmd.task_id.to_string(),
            cmd.task_title.to_string(),
            cmd.task_description.map(|s| s.to_string()),
            project_id.clone(),
            cmd.from_id.to_string(),
            cmd.to_agent_id.to_string(),
        );

        let content = serde_json::to_string(&payload).map_err(|e| {
            err!(Internal, "failed to serialize task assignment message").with_source(e)
        })?;

        // 任务派单是「发起任务那条消息」的衍生消息：现场反查一次父消息，
        // 继承链根 / 外部话题 / 会话坐标，使派单 → 回执 → 收尾与用户原始提问
        // 同处一条链。旧实现 reply_to_id=None + root_id=自身，等于每次派单都
        // 另起新链，链路信息在落库那一刻就断了。
        // 父消息查不到 / 无锚点（系统触发、存量任务）时退回自身为链根，
        // 再退一步用本轮入口消息（ctx.trigger_message_id）兜底继承链根与群上下文，
        // 与 send_to_agent / send_to_user / send_tool_call_request 的 fallback 口径一致。
        let (mut chain_root_id, mut inherited_thread_id, mut inherited_chat_id) = match cmd
            .reply_to_id
        {
            Some(parent_id) => match self.message_dal.find_by_id(ctx.clone(), parent_id).await {
                Ok(Some(parent)) => (
                    parent.po.root_id.unwrap_or_else(|| parent_id.to_string()),
                    parent.po.thread_id,
                    parent.po.chat_id,
                ),
                // ⚠️ 「父消息不存在」与「查询失败」都降级为自成链根，但必须留痕：
                // 链锚点丢失后派单 / 回执 / 收尾各自独立，排障时看不到任何声明。
                Ok(None) => {
                    log_warn!(
                        ctx,
                        "send_task_assignment",
                        parent_message_id = %parent_id,
                        task_id = %cmd.task_id,
                        "派单父消息不存在，链根退回派单自身（链路锚点丢失）"
                    );
                    (id.clone(), None, None)
                }
                Err(e) => {
                    log_warn!(
                        ctx,
                        "send_task_assignment",
                        parent_message_id = %parent_id,
                        task_id = %cmd.task_id,
                        error = ?e,
                        "派单父消息查询失败，链根退回派单自身（链路锚点丢失）"
                    );
                    (id.clone(), None, None)
                }
            },
            None => (id.clone(), None, None),
        };

        // trigger 兜底（与 resolve_chain_and_group_context 同口径）：reply_to 缺失、
        // 或父消息查不到继承不到链根时，从本轮入口消息继承链根；thread_id / chat_id
        // 缺失时同样用它补齐（「有因就挂在因上」——派单不再另起新链）。
        let trigger_id = ctx
            .trigger_message_id()
            .map(String::as_str)
            .filter(|t| cmd.reply_to_id != Some(*t) && *t != id.as_str());
        if let Some(trigger_id) = trigger_id
            && (chain_root_id == id || inherited_thread_id.is_none() || inherited_chat_id.is_none())
            && let Ok(Some(parent)) = self.message_dal.find_by_id(ctx.clone(), trigger_id).await
        {
            if chain_root_id == id {
                chain_root_id = parent
                    .po
                    .root_id
                    .clone()
                    .unwrap_or_else(|| trigger_id.to_string());
            }
            if inherited_thread_id.is_none() {
                inherited_thread_id = parent.po.thread_id;
            }
            if inherited_chat_id.is_none() {
                inherited_chat_id = parent.po.chat_id;
            }
        }

        let mut po = MessagePo::new(
            id.clone(),
            project_id,
            Some(cmd.task_id.to_string()),
            cmd.from_id.to_string(),
            cmd.to_agent_id.to_string(),
            cmd.from_role,
            MessageRole::Agent,
            MessageType::TaskAssignment,
            content,
            None,
            Default::default(),
            cmd.reply_to_id.map(str::to_string),
            Some(chain_root_id),
            ctx.organization_id().cloned(),
            cmd.from_id.to_string(),
        );
        po.thread_id = inherited_thread_id;
        po.chat_id = inherited_chat_id;
        // 所属用户：派单动作发布时快照（任务行的 root_user_id），缺失回落当轮 ctx。
        // ⚠️ 不能从 `from_id` 推导：from 现在是真实派发者 Agent，不代表归属。
        po.root_user_id = if cmd.root_user_id.is_empty() {
            ctx.user_id().cloned().unwrap_or_default()
        } else {
            cmd.root_user_id.to_string()
        };

        let message = Message::from_po(po);
        let ctx = enrich_ctx!(&ctx, &message);
        self.message_dal.save_message(ctx.clone(), &message).await?;

        Ok(message)
    }

    async fn deliver_message(
        &self,
        ctx: RequestContext,
        cmd: DeliverMessageCommand<'_>,
    ) -> Result<crate::service::dal::message_channel::DeliveryResult> {
        // 1. 投递到已配置的消息渠道（飞书/微信/钉钉等）
        // 飞书凭证由渠道 DAL 按引用 ID 直查凭证行（主键查询，无需预加载用户）
        //
        // 渠道入站消息走 `sse_only`：它本就来自该渠道，回灌会形成回声。
        // 出站引用回复：按出站消息的 reply_to_id 反查父消息一次，产出渠道无关的
        // 回复目标（父消息外部渠道键 + 话题 ID），透传给渠道 DAL 决定是否走
        // 「引用回复」端点。查不到父消息 → None；父消息无外部键时沿 root 上溯链根，
        // 链根也无 → None，渠道侧降级普通发送。
        // 主键点查、成本极低；父消息的上下文无法跨「创建 → 推送」两段异步在内存传递。
        let reply_target = self.resolve_reply_target(&ctx, cmd.message).await?;

        // 出站目标优先级：引用回复（reply_target 已在上方解析）→ 消息来源群
        // （chat_id 自带/沿链继承，定向本 Agent 的群渠道）→ 项目绑定群 →
        // sender↔user 的 P2P 会话绑定定向（S5，仅无群目标且无引用回复时）→ 私聊兜底。
        // 有引用回复时不另选群，避免覆盖飞书原消息上下文。
        let sender_agent_id = (cmd.message.po.from_role == MessageRole::Agent)
            .then_some(cmd.message.po.from_id.as_str());
        let group_target = self
            .resolve_outbound_group_target(
                ctx.clone(),
                cmd.message.po.chat_id.as_deref(),
                cmd.message.po.project_id.as_deref(),
                reply_target.is_some(),
                sender_agent_id,
            )
            .await;

        // 出站私聊定向（S5）：有群目标不抢（仍走群）；有引用回复已定落点（不另选目标）。
        // 只在「无群目标 + 无引用回复」时尝试 sender ↔ user 的 P2P 会话绑定直发：
        // 命中 → 与 group_target 同一「定向目标」形态 (channel_id, chat_id) 走单渠道直发；
        // 未命中 → None → 回落 deliver_message 原私聊兜底。
        let target = match group_target {
            Some(group_target) => Some(group_target),
            None if reply_target.is_none() => {
                self.resolve_outbound_p2p_target(
                    ctx.clone(),
                    cmd.user_id,
                    cmd.message.po.project_id.as_deref(),
                    sender_agent_id,
                )
                .await
            }
            None => None,
        };

        let channel_result = if cmd.options.channels {
            self.deliver_external_channels(
                &ctx,
                cmd.message,
                Some(cmd.user_id),
                target,
                reply_target,
            )
            .await?
        } else {
            crate::service::dal::message_channel::DeliveryResult::empty()
        };

        // 2. 投递到 SSE 长连接（如果用户有在线连接）
        let sse_delivered = if cmd.options.sse {
            let sse_payload = build_sse_payload(cmd.message);
            self.message_push_dal
                .push_to_sse(ctx, cmd.user_id, &sse_payload)
                .await
                .map(|r| r.delivered_count)
                .unwrap_or(0)
        } else {
            0
        };

        Ok(crate::service::dal::message_channel::DeliveryResult {
            total: channel_result.total,
            success: channel_result.success,
            failed: channel_result.failed,
            details: channel_result.details,
            sse_delivered,
        })
    }

    async fn deliver_projection(
        &self,
        ctx: RequestContext,
        message: &Message,
        from_agent_id: &str,
        project_id: Option<&str>,
    ) -> Result<crate::service::dal::message_channel::DeliveryResult> {
        // 群目标：Agent→Agent 站内消息在飞书上无法私聊，必须投到群里；
        // 优先用消息来源群，没有来源群时才退回项目绑定群，两者皆无 => 不投影。
        // ⚠️ 渠道绑定的 Agent 必须与产出方 from_agent_id 一致，否则不投影——
        // 不能借别人 bot 发言（见 resolve_outbound_group_target 门闩）。
        let Some(group_target) = self
            .resolve_outbound_group_target(
                ctx.clone(),
                message.po.chat_id.as_deref(),
                project_id,
                false,
                Some(from_agent_id),
            )
            .await
        else {
            return Ok(crate::service::dal::message_channel::DeliveryResult::empty());
        };
        // 与主链路共用 reply_target 解析和外部渠道投递执行口，只把「目标怎么选」
        // 留在 resolve_outbound_group_target，两路不再各写一遍降级/附件逻辑。
        let reply_target = self.resolve_reply_target(&ctx, message).await?;
        self.deliver_external_channels(&ctx, message, None, Some(group_target), reply_target)
            .await
    }

    async fn send_receipt(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        kind: ReceiptKind,
        target: ReceiptTarget,
    ) -> Result<()> {
        self.message_channel_dal
            .send_receipt(ctx, channel_id, kind, target)
            .await
    }

    async fn subscribe_sse(
        &self,
        ctx: RequestContext,
        user_id: &str,
    ) -> Result<super::SubscribeResult> {
        let connection_id = common::id::TimeId::generate().to_string();
        let receiver = self
            .message_push_dal
            .subscribe_sse(ctx, user_id, &connection_id)
            .await;
        Ok(super::SubscribeResult {
            connection_id,
            receiver,
        })
    }

    async fn unsubscribe_sse(&self, ctx: RequestContext, connection_id: &str) -> Result<()> {
        self.message_push_dal
            .unsubscribe_sse(ctx, connection_id)
            .await;
        Ok(())
    }

    async fn push_message_update(
        &self,
        ctx: RequestContext,
        user_id: &str,
        event: common::api::MessageUpdateEvent,
    ) -> Result<()> {
        let user_id = user_id.trim();
        if user_id.is_empty() {
            return Ok(());
        }
        let payload = match serde_json::to_string(&event) {
            Ok(p) => p,
            Err(e) => {
                log_warn!(ctx, "message_update", error = ?e, "序列化消息更新事件失败");
                return Ok(());
            }
        };
        match self
            .message_push_dal
            .push_json_to_sse(ctx.clone(), user_id, &payload)
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => {
                // 展示增强，推送失败不影响业务主流程
                log_warn!(ctx, "message_update", user_id = %user_id, error = ?e, "推送消息更新事件失败");
                Ok(())
            }
        }
    }
}

/// 投递侧「所属用户」推导（消息三身份之一，见 `MessagePo::root_user_id`）
///
/// - 发送方本身就是用户 → 用它自己：用户发来的消息，归属就是发件人，
///   此刻 `ctx.user_id` 反而是不相关的调用方上下文；
/// - Agent / System 发送 → 取当轮 `ctx.user_id()`：Agent 的所属用户由入口
///   消息的 `root_user_id` 还原（`consumer::message::rebuild_context`），
///   这正是工具凭据与用户画像的同一份来源。
///
/// 空串表示无归属（A2A、纯系统触发），消费侧不会凭空造用户。
fn sender_root_user_id(ctx: &RequestContext, from_role: MessageRole, from_id: &str) -> String {
    if from_role == MessageRole::User {
        from_id.to_string()
    } else {
        ctx.user_id().cloned().unwrap_or_default()
    }
}

impl MessageDomainImpl {
    /// 落库前一次性定死链根与群上下文（`send_to_agent` / `send_to_user_with_type` /
    /// `send_tool_call_request` 共用）：
    /// 1. 有 `reply_to_id` → 查父消息继承 `root_id` / `thread_id` / `chat_id`；
    /// 2. 没有 `reply_to_id` → 用 `ctx.trigger_message_id()` 查本次唤醒的入口消息，
    ///    继承**链根**与群上下文（「有因就挂在因上」：协作转发 / 框架主动发消息这类
    ///    无 reply 锚点的衍生消息照旧归到本轮入口消息所在的链，不再各自另起新链）；
    /// 3. 仍缺 `thread_id` / `chat_id`（有 `reply_to_id` 但父消息没带）→ 同样用
    ///    `ctx.trigger_message_id()` 补齐，且 `reply_to_id != trigger` 防重复计算；
    /// 4. 都没有 → 当前消息自身为链根。
    ///
    /// 只继承链根与群上下文，**不**因此设 `reply_to_id`：链根归属与「回复关系」是
    /// 两回事，不制造一条指向入口消息的回复关系。`reply_to_id` 存在但父消息查不到时
    /// 维持原边界（链根退回自身，不拿 trigger 顶替）。
    async fn resolve_chain_and_group_context(
        &self,
        ctx: &RequestContext,
        reply_to_id: Option<&str>,
        own_id: &str,
    ) -> (String, Option<String>, Option<String>) {
        let (mut root_id, mut thread_id, mut chat_id) = match reply_to_id {
            Some(parent_id) => match self.message_dal.find_by_id(ctx.clone(), parent_id).await {
                Ok(Some(parent)) => (
                    parent.po.root_id.unwrap_or_else(|| parent_id.to_string()),
                    parent.po.thread_id,
                    parent.po.chat_id,
                ),
                _ => (own_id.to_string(), None, None),
            },
            None => (own_id.to_string(), None, None),
        };
        // 无 reply 锚点时链根也从 trigger 继承；有 reply 锚点时只补缺失的群上下文
        let inherit_root = reply_to_id.is_none();
        if (inherit_root || thread_id.is_none() || chat_id.is_none())
            && let Some(trigger_id) = ctx.trigger_message_id()
            && reply_to_id != Some(trigger_id.as_str())
            && trigger_id.as_str() != own_id
            && let Ok(Some(parent)) = self.message_dal.find_by_id(ctx.clone(), trigger_id).await
        {
            if inherit_root {
                root_id = parent
                    .po
                    .root_id
                    .clone()
                    .unwrap_or_else(|| trigger_id.to_string());
            }
            if thread_id.is_none() {
                thread_id = parent.po.thread_id;
            }
            if chat_id.is_none() {
                chat_id = parent.po.chat_id;
            }
        }
        (root_id, thread_id, chat_id)
    }

    /// 按 `reply_to_id` 反查父消息外部键，产出渠道无关的引用回复目标。
    /// 查不到父消息 → None；父消息有外部键 → 原路取父。
    /// 父消息无外部键（站内消息）时沿 `root_id` 上溯链根，取链根的外部键 + thread_id + chat_id；
    /// 链根也无外部键 → None，渠道侧降级普通发送。
    async fn resolve_reply_target(
        &self,
        ctx: &RequestContext,
        message: &Message,
    ) -> Result<Option<ReplyTarget>> {
        let Some(parent_id) = message.po.reply_to_id.as_deref() else {
            return Ok(None);
        };
        let Some(parent) = self.message_dal.find_by_id(ctx.clone(), parent_id).await? else {
            return Ok(None);
        };
        // 父消息已落外部键 → 原路返回（行为不变）。
        if let Some(external_key) = parent.po.external_key.filter(|k| !k.is_empty()) {
            return Ok(Some(ReplyTarget {
                external_key,
                thread_id: parent.po.thread_id,
                chat_id: parent.po.chat_id,
            }));
        }
        // 链根兜底：父消息是站内消息（external_key 为空）时，沿 root_id 上溯到链根。
        // guard：无 root / root 是消息自身 / root 就是刚查过的父 → 不查，直接 None
        // （防自引用，也避免重复查同一条）。
        let root_id = parent
            .po
            .root_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(message.po.root_id.as_deref().filter(|s| !s.is_empty()));
        let Some(root_id) = root_id else {
            return Ok(None);
        };
        if root_id == message.po.id || root_id == parent_id {
            return Ok(None);
        }
        let Some(root) = self.message_dal.find_by_id(ctx.clone(), root_id).await? else {
            return Ok(None);
        };
        Ok(root
            .po
            .external_key
            .filter(|k| !k.is_empty())
            .map(|external_key| ReplyTarget {
                external_key,
                thread_id: root.po.thread_id,
                chat_id: root.po.chat_id,
            }))
    }

    /// 外部渠道投递的唯一执行口：正文降级、附件提取与目标渠道分发。
    /// 主链路与 Agent→Agent 群投影共用，避免两处逻辑漂移。
    ///
    /// - `target = Some((channel_id, chat_id))`：**定向目标**直发（群目标与 sender↔user
    ///   的 P2P 定向共用同一形态）——只投该渠道，出站副本的 `chat_id` 指向该会话；
    ///   `reply_target` 存在时渠道 DAO 走引用回复端点并忽略它。
    /// - `target = None`：按用户全部活跃渠道分发（仅主链路调用；群投影无群目标
    ///   时提前返回，绝不退化成私聊）。此时 `user_id` 必为 `Some`，否则报错防呆。
    async fn deliver_external_channels(
        &self,
        ctx: &RequestContext,
        message: &Message,
        user_id: Option<&str>,
        target: Option<(String, String)>,
        reply_target: Option<ReplyTarget>,
    ) -> Result<crate::service::dal::message_channel::DeliveryResult> {
        // 外部渠道出站降级（批2）：协议引用（[文本](attachment:id) 等）在
        // 渠道分发前统一降级为纯文本占位（[附件：名]/[产物：名]，未命中快照
        // 兜底防悬空）——lark/wechat/email 渠道 DAL 收到的即降级文本，零改动；
        // SSE 站内不降级（原样推送，前端 chip 渲染）。
        let (attachments, artifacts) = resource_resolver::resolve_message_resources(
            ctx,
            &self.attachment_dal,
            &self.artifact_dal,
            message.content(),
        )
        .await;
        let registry = resource_resolver::build_resolved_registry(attachments, artifacts);
        // 纯附件消息（正文即附件 id + file_meta）不是 markdown 引用：外部渠道
        // 不该收到一串裸 id，换成与混排一致的 `[附件：名]` 占位。
        let mut degraded = match message.file_meta() {
            Some(meta) => {
                let name = std::path::Path::new(&meta.file_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("附件");
                format!("[附件：{name}]")
            }
            None => resource_resolver::degrade_content_for_external(message.content(), &registry),
        };
        // 出站附件（图片 + 文档等）：在降级前从原文提取，字节随渠道 payload
        // 透传；SSE 站内仍走原文，由前端自行渲染。无引用时零 IO。
        // file_meta 形态的正文即附件 id，单独传入，避免解析成 markdown 引用。
        let direct_attachment_id = message.file_meta().map(|_| message.content());
        let outbound_batch = resource_resolver::extract_outbound_attachments(
            ctx,
            &self.attachment_dal,
            message.content(),
            direct_attachment_id,
        )
        .await;
        // 附件是站内资产，创建时不设渠道上限；发不出去是推送时才知道的事。
        // 超限的跳过字节，但必须在正文里说清——否则用户只看到占位、
        // 以为附件丢了。正文若已以换行结尾，先裁掉再加提示（避免空行叠加）。
        if !outbound_batch.skipped.is_empty() {
            let trimmed = degraded.trim_end_matches('\n').len();
            degraded.truncate(trimmed);
            degraded.push_str(&resource_resolver::skipped_attachment_notice(
                &outbound_batch.skipped,
            ));
        }
        // 降级零改动（无协议引用，幂等）→ 原消息分发；有改动或需改写目标群 →
        // 局部副本，仅作用于本次渠道分发，库内消息保持协议原文（SSE 站内同原文）。
        let outbound_message;
        let outbound = if degraded != message.content() || target.is_some() {
            let mut po = message.po.clone();
            if degraded != message.content() {
                po.content = degraded;
            }
            if let Some((_, chat_id)) = &target {
                po.chat_id = Some(chat_id.clone());
            }
            outbound_message = Message::from_po(po);
            &outbound_message
        } else {
            message
        };
        match (target, user_id) {
            (Some((channel_id, _)), _) => {
                // 定向渠道（群目标 / sender↔user 的 P2P 定向共用）：只投定向目标里的
                // 那一个 bot 渠道（群＝当初入站命中的渠道；P2P＝p2p 会话绑定的渠道），
                // 避免按用户全部渠道广播——否则微信等渠道会拿到飞书 chat_id 误用。
                self.message_channel_dal
                    .deliver_to_channels(
                        ctx.clone(),
                        outbound,
                        std::slice::from_ref(&channel_id),
                        reply_target,
                        &outbound_batch.attachments,
                    )
                    .await
            }
            (None, Some(user_id)) => {
                // 有来源（飞书消息链，原样回复）或未绑群（DAO 走私聊兜底）：
                // 维持原有「按用户全部活跃渠道 + scope_project 过滤」投放。
                self.message_channel_dal
                    .deliver_message(
                        ctx.clone(),
                        outbound,
                        user_id,
                        reply_target,
                        &outbound_batch.attachments,
                    )
                    .await
            }
            (None, None) => {
                bail_err!(Internal, "外部渠道投递缺少群目标与目标用户")
            }
        }
    }
}
