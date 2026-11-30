//! 任务/项目/Agent/工具调用 状态映射

use common::api::{AuthorizationStatusDto, ToolCallStatusDto};
use common::enums::AgentStatus;
use common::enums::artifact::ArtifactSourceType;
use common::enums::cron_trigger::TriggerType;
use common::enums::mcp_server::{McpServerStatus, McpTransport};
use common::enums::message_channel::{ChannelStatus, ChannelType};
use common::enums::skill::{SkillAuthorType, SkillStatus};

/// Agent 生命周期状态中文文案（0=已删除, 1=面试中, 2=待入职, 3=已入职, 4=已离职,
/// 5=待离职, 6=初创）
///
/// 初创 = 刚创建：只持有出生自带的神经能力，职业选择发生在「初创 → 面试中」这条边上。
/// 单一事实源：避免各页面散写生命周期映射。
pub fn agent_lifecycle_text(status: i32) -> &'static str {
    match status {
        0 => "已删除",
        1 => "面试中",
        2 => "待入职",
        3 => "已入职",
        4 => "已离职",
        5 => "待离职",
        6 => "初创",
        _ => "未知",
    }
}

/// Agent 生命周期状态徽章 class（单一事实源）。
/// 与 `agent_runtime_badge` 对齐：统一走 `badge hud-badge badge-sm`，尺寸一致。
pub fn agent_lifecycle_badge(status: i32) -> &'static str {
    match status {
        0 => "badge hud-badge badge-sm badge-error",
        1 => "badge hud-badge badge-sm badge-warning",
        2 => "badge hud-badge badge-sm badge-info",
        3 => "badge hud-badge badge-sm badge-success",
        4 => "badge hud-badge badge-sm badge-neutral",
        5 => "badge hud-badge badge-sm badge-ghost",
        _ => "badge hud-badge badge-sm badge-ghost",
    }
}

/// Agent 头像状态警示环 class（单一事实源）。
///
/// 生命周期语义着色：待离职(5)=黄环（交接期警示） / 已离职(4)=红环（生命周期终止），
/// 其余状态无环。配合 `agent_lifecycle_text` 让头像一眼可辨在役状态。
pub fn avatar_status_ring(status: i32) -> &'static str {
    match status {
        5 => "ring-2 ring-warning ring-offset-2 ring-offset-base-100",
        4 => "ring-2 ring-error ring-offset-2 ring-offset-base-100",
        _ => "",
    }
}

/// Agent 状态选项（列表筛选下拉 / 详情页切换器共用，单一事实源）。
///
/// 排除 0=已删除：删除走删除按钮（受 [`agent_deletable`] 门禁约束），
/// 不作为可切换/可筛选目标，避免状态切换器成为绕过门禁的直删入口。
pub fn agent_status_options() -> &'static [(i32, &'static str)] {
    &[
        (1, "面试中"),
        (2, "待入职"),
        (3, "已入职"),
        (4, "已离职"),
        (5, "待离职"),
        (6, "初创"),
    ]
}

/// Agent 当前状态是否允许删除（与后端 delete_agent 门禁对齐）。
///
/// 在役（已入职）/ 交接中（待离职）必须先完成离职流转
/// （已入职 → 待离职 → 已离职），其余状态均可软删除。
pub fn agent_deletable(status: i32) -> bool {
    !matches!(
        AgentStatus::from(status),
        AgentStatus::Onboarded | AgentStatus::PendingOffboard
    )
}

/// 任务状态文本（0=已取消, 1=待处理, 2=进行中, 3=已完成, 4=已归档, 5=待验收）
pub fn task_status_text(status: i32) -> &'static str {
    match status {
        0 => "已取消",
        1 => "待处理",
        2 => "进行中",
        3 => "已完成",
        4 => "已归档",
        5 => "待验收",
        _ => "未知",
    }
}

/// 任务状态徽章 class（0=error, 1=info, 2=primary, 3=success, 4=neutral, 5=warning）
pub fn task_status_badge(status: i32) -> &'static str {
    match status {
        0 => "badge hud-badge badge-sm badge-error",
        1 => "badge hud-badge badge-sm badge-info",
        2 => "badge hud-badge badge-sm badge-primary",
        3 => "badge hud-badge badge-sm badge-success",
        4 => "badge hud-badge badge-sm badge-neutral",
        // 待验收=「等待人工确认」：用 warning 琥珀，与进行中(primary)区分，
        // 同 authorization_status_badge 的「需人工介入」语义，不引入新色系。
        5 => "badge hud-badge badge-sm badge-warning",
        _ => "badge hud-badge badge-sm badge-neutral",
    }
}

/// 进度条 HUD 色调（0-25=warning, 26-50=primary, 51-75=accent, 76-100=success）
/// 供 `HudProgress` 的 `tone` 复用。
pub fn progress_tone(progress: i32) -> &'static str {
    match progress {
        0..=25 => "warning",
        26..=50 => "primary",
        51..=75 => "accent",
        76..=100 => "success",
        _ => "primary",
    }
}

/// 项目状态文本（0=已删除, 1=进行中, 2=已完成, 3=已归档）
pub fn project_status_text(status: i32) -> &'static str {
    match status {
        0 => "已删除",
        1 => "进行中",
        2 => "已完成",
        3 => "已归档",
        _ => "未知",
    }
}

/// 项目状态徽章 class（0=error, 1=primary, 2=success, 3=neutral）
pub fn project_status_badge(status: i32) -> &'static str {
    match status {
        0 => "badge hud-badge badge-sm badge-error",
        1 => "badge hud-badge badge-sm badge-primary",
        2 => "badge hud-badge badge-sm badge-success",
        3 => "badge hud-badge badge-sm badge-neutral",
        _ => "badge hud-badge badge-sm badge-neutral",
    }
}

/// 自定义标签（tag / chip）统一样式：中性 soft chip，随主题自适应。
///
/// 用于项目标签、Agent 角色/能力、工具标签等用户自定义文本，
/// 与状态徽章（filled 实底）形成「状态 vs 属性」的视觉层级区分，
/// 避免之前 `badge badge-outline`（透明割裂）/ `badge badge-ghost`（近乎隐身）的混排问题。
pub fn tag_chip() -> &'static str {
    "badge orz-tag badge-sm"
}

/// 配置维度徽章（HUD 玻璃徽章，单一事实源）。
///
/// 用于在设置页等场景标注某配置项的归属维度：
/// - 服务级（默认）：跟随当前访问环境（如后端 API 地址，存 localStorage）
/// - 组织级：跟随当前组织、全局生效（如消息向量索引开关）
///
/// 与状态徽章共用 `badge hud-badge badge-sm` 基底，保持尺寸与质感一致，
/// 避免页面散写 `badge` 颜色类。
pub fn config_dimension_badge(level: &str) -> &'static str {
    match level {
        "org" => "badge hud-badge badge-sm badge-primary",
        _ => "badge hud-badge badge-sm badge-ghost", // 服务级为默认分支
    }
}

/// 授权 / 登录状态徽章（单一事实源）。
///
/// 取代原先散落在 finance 各页面、且一律用 `badge-ghost`（几乎不可见）的写法：
/// - 已登录 / 已授权 → success(绿)
/// - 未登录 → warning(琥珀)
/// - 未授权 / 用户未授权 → error(红)
pub fn auth_state_badge(state: &str) -> &'static str {
    match state {
        "已登录" | "已授权" | "用户已授权" => "badge hud-badge badge-sm badge-success",
        "未登录" => "badge hud-badge badge-sm badge-warning",
        "未授权" | "用户未授权" => "badge hud-badge badge-sm badge-error",
        _ => "badge hud-badge badge-sm badge-ghost",
    }
}

/// 优先级徽章（实心色阶，清晰可读）。
///
/// 配色与看板（kanban_canvas）保持一致：
/// 0=默认(中性) / 1-5=警示(琥珀) / >5=紧急(红)。
pub fn priority_badge(priority: i32) -> &'static str {
    match priority {
        p if p > 5 => "badge hud-badge badge-sm badge-error",
        p if p > 0 => "badge hud-badge badge-sm badge-warning",
        _ => "badge hud-badge badge-sm badge-neutral",
    }
}

/// Agent 运行时状态徽章（单一事实源，i32 版）。
///
/// 语义（对齐后端 `AgentRuntimeState`）：
/// 空闲(0)=success(绿) / 休息中(1)=neutral(灰) / 忙碌(2)=warning(琥珀，≠异常) / 未知=ghost。
/// 取代原先分散在 workspace / chat 中彼此冲突的三套映射。
pub fn agent_runtime_badge(state: i32) -> &'static str {
    match state {
        0 => "badge hud-badge badge-sm badge-success",
        1 => "badge hud-badge badge-sm badge-neutral",
        2 => "badge hud-badge badge-sm badge-warning",
        _ => "badge hud-badge badge-sm badge-ghost",
    }
}

/// Agent 运行时状态中文文案（0=空闲, 1=休息中, 2=忙碌）。
///
/// 单一事实源：原先散落在聊天侧栏的私有映射，随头像气泡组件一起上收。
pub fn agent_runtime_text(state: i32) -> &'static str {
    match state {
        0 => "空闲",
        1 => "休息中",
        2 => "忙碌",
        _ => "未知",
    }
}

/// Agent 运行时状态徽章（单一事实源，字符串版，用于运行时 Agent 列表）。
///
/// 与 [`agent_runtime_badge`]（i32 版）互为镜像，统一的字符串态映射来源。
/// 当前调用方（HUD 顶部状态条走计数聚合）尚未直接消费，保留为统一事实源以待
/// 运行时 Agent 列表面板接入，故显式 allow。
#[allow(dead_code)]
pub fn agent_runtime_badge_str(state: &str) -> &'static str {
    match state {
        "idle" => "badge hud-badge badge-sm badge-success",
        "resting" => "badge hud-badge badge-sm badge-neutral",
        "busy" => "badge hud-badge badge-sm badge-warning",
        _ => "badge hud-badge badge-sm badge-ghost",
    }
}

/// 思考轨迹的「进行中」徽章（单一事实源，未收尾时才有）
///
/// 落盘契约里逐轮增量行标 `partial=true`，DTO 对外翻成 `finished=false`。
/// 这里只对**未收尾**的 run 返回样式：已结束是常态，额外标一个「已结束」只会
/// 给列表加噪音；进行中用 warning（琥珀）—— 与 Agent 运行时「忙碌」同色阶，
/// 表达「还在跑」而不是「出了异常」。
///
/// 返回 `None` 即不渲染，调用方用 `if let Some(class)` 承接，别自己散写颜色类。
pub fn think_trace_running_badge(finished: bool) -> Option<&'static str> {
    (!finished).then_some("badge hud-badge badge-sm badge-warning")
}

/// 任务状态对应的 HUD 风格颜色（hex，适配深色背景）
///
/// 颜色语义与 `task_status_badge` 对齐，但用更鲜艳的 hex 值适配 HUD 深色背景：
/// - 0 已取消：红色 #ef4444
/// - 1 待处理：蓝色 #3b82f6
/// - 2 进行中：HUD 主色橙 #fa520f
/// - 3 已完成：绿色 #10b981
/// - 4 已归档：灰色 #6b7280
/// - 5 待验收：琥珀 #f59e0b（等待人工确认，与进行中 HUD 橙区分）
pub fn task_status_color(status: i32) -> &'static str {
    match status {
        0 => "#ef4444",
        1 => "#3b82f6",
        2 => "#fa520f",
        3 => "#10b981",
        4 => "#6b7280",
        5 => "#f59e0b",
        _ => "#6b7280",
    }
}

/// 工具调用状态中文文案（单一事实源）
pub fn tool_call_status_text(status: ToolCallStatusDto) -> &'static str {
    match status {
        ToolCallStatusDto::Started => "执行中",
        ToolCallStatusDto::Completed => "已完成",
        ToolCallStatusDto::Failed => "失败",
    }
}

/// 工具调用状态徽章 class（单一事实源）
///
/// 与 `task_status_badge` / `project_status_badge` 对齐，统一走
/// `badge hud-badge badge-sm badge-xxx`，尺寸与语义一致。
pub fn tool_call_status_badge(status: ToolCallStatusDto) -> &'static str {
    match status {
        ToolCallStatusDto::Started => "badge hud-badge badge-sm badge-info",
        ToolCallStatusDto::Completed => "badge hud-badge badge-sm badge-success",
        ToolCallStatusDto::Failed => "badge hud-badge badge-sm badge-error",
    }
}

/// 工具授权单状态中文文案（单一事实源，六态对齐后端 `AuthorizationStatusDto`）
pub fn authorization_status_text(status: AuthorizationStatusDto) -> &'static str {
    match status {
        AuthorizationStatusDto::Pending => "待审批",
        AuthorizationStatusDto::Active => "已生效",
        AuthorizationStatusDto::Expired => "已过期",
        AuthorizationStatusDto::Revoked => "已撤销",
        AuthorizationStatusDto::Rejected => "已拒绝",
        AuthorizationStatusDto::Consumed => "已消耗",
    }
}

/// 工具授权单状态徽章 class（单一事实源）。
///
/// 语义分层：待审批=warning（需人工介入，唯一非终态的动作项）/ 已生效=success /
/// 已拒绝·已撤销=error（人为否决）/ 已过期·已消耗=neutral（自然终结，非异常）。
/// 与 `tool_call_status_badge` 共用 `badge hud-badge badge-sm` 基底，尺寸一致。
pub fn authorization_status_badge(status: AuthorizationStatusDto) -> &'static str {
    match status {
        AuthorizationStatusDto::Pending => "badge hud-badge badge-sm badge-warning",
        AuthorizationStatusDto::Active => "badge hud-badge badge-sm badge-success",
        AuthorizationStatusDto::Rejected | AuthorizationStatusDto::Revoked => {
            "badge hud-badge badge-sm badge-error"
        }
        AuthorizationStatusDto::Expired | AuthorizationStatusDto::Consumed => {
            "badge hud-badge badge-sm badge-neutral"
        }
    }
}

/// 授权单是否可撤销（对齐后端 domain 门禁：终态 Expired/Revoked/Rejected/Consumed 不可撤销）
pub fn authorization_revocable(status: AuthorizationStatusDto) -> bool {
    matches!(
        status,
        AuthorizationStatusDto::Pending | AuthorizationStatusDto::Active
    )
}

/// 技能「作者类型」徽章 class（单一事实源，HUD 风格对齐）。
///
/// 设计准则：**作者类型是「属性/类别」而非状态**，因此走中性 `orz-tag` chip
/// （对齐 tag_chip 的基底 class），而非彩色 hud-badge 玻璃徽章，以保证：
/// - 和状态徽章（Expired / Published / Draft）形成视觉层级差；
/// - 和角色/能力/标签等其他属性徽章在全站点保持同一视觉语言。
///
/// 语义区分通过颜色填充而非形状差异：
/// - Agent = 青蓝 orz-tag + badge-info（系统/自动产物）
/// - User  = 中性 orz-tag（人类作者，默认）
pub fn skill_author_type_badge(author_type: SkillAuthorType) -> &'static str {
    match author_type {
        SkillAuthorType::Agent => "badge orz-tag badge-sm badge-info",
        SkillAuthorType::User => "badge orz-tag badge-sm",
    }
}

/// 技能「作者类型」中文文案（单一事实源）。
pub fn skill_author_type_text(author_type: SkillAuthorType) -> &'static str {
    match author_type {
        SkillAuthorType::Agent => "Agent 创作",
        SkillAuthorType::User => "用户创作",
    }
}

/// 对任意长 ID（UUID / ulid / object_id）截取短展示形式（前 6 后 4），
/// 用于作者 ID 这类"一眼识别但不占空间"的场景；ID 不足 10 位直接原样返回。
pub fn short_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    let n = chars.len();
    if n <= 10 {
        return id.to_string();
    }
    let head: String = chars[..6].iter().collect();
    let tail: String = chars[n - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// 组织组网连接状态文案（对齐后端 `OrganizationLinkStatus`：1=Active 0=Revoked）。
pub fn org_link_status_text(status: i32) -> &'static str {
    match status {
        1 => "已建联",
        0 => "已断联",
        _ => "未知",
    }
}

/// 组织组网连接状态徽章（单一事实源）。
///
/// 已建联(1)=success(绿) / 已断联(0)=error(红) / 未知=ghost。
pub fn org_link_status_badge(status: i32) -> &'static str {
    match status {
        1 => "badge hud-badge badge-sm badge-success",
        0 => "badge hud-badge badge-sm badge-error",
        _ => "badge hud-badge badge-sm badge-ghost",
    }
}

/// 联邦合约状态文案（对齐后端 `FederationContractState`：`active` / `terminated`）。
///
/// 无 active 合约 = 对端无任何能力（fail-closed），故 terminated 是显式熔断态。
pub fn contract_state_text(state: &str) -> &'static str {
    match state {
        "active" => "生效中",
        "terminated" => "已终止",
        _ => "未知",
    }
}

/// 联邦合约状态徽章（单一事实源）。
///
/// 生效中=success(绿) / 已终止=error(红) / 未知=ghost。
pub fn contract_state_badge(state: &str) -> &'static str {
    match state {
        "active" => "badge hud-badge badge-sm badge-success",
        "terminated" => "badge hud-badge badge-sm badge-error",
        _ => "badge hud-badge badge-sm badge-ghost",
    }
}

/// 联邦能力项的人读标签（对齐后端已知能力白名单 `CAPABILITY_*`）。
///
/// 未知能力原样返回（不静默吞掉，便于发现服务端新增能力后前端未同步）。
pub fn capability_label(cap: &str) -> String {
    match cap {
        common::api::CAPABILITY_A2A_TASK => "跨组织任务委派".to_string(),
        other => other.to_string(),
    }
}

/// 联邦能力项的能力说明（编辑弹层里解释"放开它意味着什么"）。
pub fn capability_desc(cap: &str) -> String {
    match cap {
        common::api::CAPABILITY_A2A_TASK => {
            "允许对端在项目中通过 @ 提及本组织 Agent 的方式委派任务".to_string()
        }
        other => format!("未知能力：{other}"),
    }
}

/// 消息渠道类型中文文案（列表 / 详情共用，单一事实源）。
/// Display 给的是机器值（lark / a2a_callback…），展示层统一转中文。
pub fn channel_type_text(t: ChannelType) -> &'static str {
    match t {
        ChannelType::Lark => "飞书",
        ChannelType::Wechat => "微信",
        ChannelType::Slack => "Slack",
        ChannelType::Email => "邮件",
        ChannelType::Webhook => "Webhook",
        ChannelType::A2aCallback => "A2A 回调",
    }
}

/// 消息渠道状态中文文案（列表 / 详情共用，单一事实源）。
pub fn channel_status_text(s: ChannelStatus) -> &'static str {
    match s {
        ChannelStatus::Active => "启用",
        ChannelStatus::Disabled => "禁用",
        ChannelStatus::Deleted => "已删除",
    }
}

/// MCP 传输协议中文文案（列表 / 详情共用，单一事实源）。
pub fn mcp_transport_text(t: McpTransport) -> &'static str {
    match t {
        McpTransport::Stdio => "Stdio",
        McpTransport::StreamableHttp => "Streamable HTTP",
    }
}

/// MCP 服务状态中文文案（列表 / 详情共用，单一事实源）。
pub fn mcp_status_text(s: McpServerStatus) -> &'static str {
    match s {
        McpServerStatus::Enabled => "启用",
        McpServerStatus::Disabled => "禁用",
        McpServerStatus::Deleted => "已删除",
    }
}

/// 触发器类型中文文案（列表 / 详情共用，单一事实源）。
pub fn trigger_type_text(t: TriggerType) -> &'static str {
    match t {
        TriggerType::Once => "一次性",
        TriggerType::Cron => "Cron",
        TriggerType::Interval => "间隔",
        TriggerType::Schedule => "日程",
    }
}

/// 技能状态中文文案（详情页 / Agent 卡片共用，单一事实源）。
pub fn skill_status_text(status: SkillStatus) -> &'static str {
    match status {
        SkillStatus::Draft => "草稿",
        SkillStatus::Published => "已发布",
        SkillStatus::Expired => "已过期",
    }
}

/// 产物来源类型中文文案（列表 / 详情共用，单一事实源）。
pub fn artifact_source_text(t: ArtifactSourceType) -> &'static str {
    match t {
        ArtifactSourceType::Attachment => "附件",
        ArtifactSourceType::GeneratedContent => "生成内容",
        ArtifactSourceType::RemoteUrl => "远程链接",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_text_maps_all_variants() {
        assert_eq!(channel_type_text(ChannelType::Lark), "飞书");
        assert_eq!(channel_type_text(ChannelType::Wechat), "微信");
        assert_eq!(channel_type_text(ChannelType::Slack), "Slack");
        assert_eq!(channel_type_text(ChannelType::Email), "邮件");
        assert_eq!(channel_type_text(ChannelType::Webhook), "Webhook");
        assert_eq!(channel_type_text(ChannelType::A2aCallback), "A2A 回调");

        assert_eq!(channel_status_text(ChannelStatus::Active), "启用");
        assert_eq!(channel_status_text(ChannelStatus::Disabled), "禁用");
        assert_eq!(channel_status_text(ChannelStatus::Deleted), "已删除");
    }

    #[test]
    fn shared_enum_text_maps_all_variants() {
        assert_eq!(trigger_type_text(TriggerType::Once), "一次性");
        assert_eq!(trigger_type_text(TriggerType::Cron), "Cron");
        assert_eq!(trigger_type_text(TriggerType::Interval), "间隔");
        assert_eq!(trigger_type_text(TriggerType::Schedule), "日程");

        assert_eq!(skill_status_text(SkillStatus::Draft), "草稿");
        assert_eq!(skill_status_text(SkillStatus::Published), "已发布");
        assert_eq!(skill_status_text(SkillStatus::Expired), "已过期");

        assert_eq!(artifact_source_text(ArtifactSourceType::Attachment), "附件");
        assert_eq!(
            artifact_source_text(ArtifactSourceType::GeneratedContent),
            "生成内容"
        );
        assert_eq!(
            artifact_source_text(ArtifactSourceType::RemoteUrl),
            "远程链接"
        );
    }

    #[test]
    fn mcp_text_maps_all_variants() {
        assert_eq!(mcp_transport_text(McpTransport::Stdio), "Stdio");
        assert_eq!(
            mcp_transport_text(McpTransport::StreamableHttp),
            "Streamable HTTP"
        );
        assert_eq!(mcp_status_text(McpServerStatus::Enabled), "启用");
        assert_eq!(mcp_status_text(McpServerStatus::Disabled), "禁用");
        assert_eq!(mcp_status_text(McpServerStatus::Deleted), "已删除");
    }

    #[test]
    fn tool_call_status_variants() {
        assert_eq!(tool_call_status_text(ToolCallStatusDto::Started), "执行中");
        assert_eq!(
            tool_call_status_badge(ToolCallStatusDto::Started),
            "badge hud-badge badge-sm badge-info"
        );
        assert_eq!(
            tool_call_status_text(ToolCallStatusDto::Completed),
            "已完成"
        );
        assert_eq!(
            tool_call_status_badge(ToolCallStatusDto::Completed),
            "badge hud-badge badge-sm badge-success"
        );
        assert_eq!(tool_call_status_text(ToolCallStatusDto::Failed), "失败");
        assert_eq!(
            tool_call_status_badge(ToolCallStatusDto::Failed),
            "badge hud-badge badge-sm badge-error"
        );
    }

    #[test]
    fn org_link_status_variants() {
        assert_eq!(org_link_status_text(1), "已建联");
        assert_eq!(
            org_link_status_badge(1),
            "badge hud-badge badge-sm badge-success"
        );
        assert_eq!(org_link_status_text(0), "已断联");
        assert_eq!(
            org_link_status_badge(0),
            "badge hud-badge badge-sm badge-error"
        );
    }

    #[test]
    fn authorization_status_variants() {
        for (status, text) in [
            (AuthorizationStatusDto::Pending, "待审批"),
            (AuthorizationStatusDto::Active, "已生效"),
            (AuthorizationStatusDto::Expired, "已过期"),
            (AuthorizationStatusDto::Revoked, "已撤销"),
            (AuthorizationStatusDto::Rejected, "已拒绝"),
            (AuthorizationStatusDto::Consumed, "已消耗"),
        ] {
            assert_eq!(authorization_status_text(status), text);
            // 统一基底：不得散写 badge 颜色类
            assert!(authorization_status_badge(status).starts_with("badge hud-badge badge-sm "));
        }
        assert_eq!(
            authorization_status_badge(AuthorizationStatusDto::Pending),
            "badge hud-badge badge-sm badge-warning"
        );
    }

    #[test]
    fn authorization_revocable_matches_terminal_rule() {
        assert!(authorization_revocable(AuthorizationStatusDto::Pending));
        assert!(authorization_revocable(AuthorizationStatusDto::Active));
        // 四终态不可撤销（对齐后端 domain::revoke_authorization 门禁）
        assert!(!authorization_revocable(AuthorizationStatusDto::Expired));
        assert!(!authorization_revocable(AuthorizationStatusDto::Revoked));
        assert!(!authorization_revocable(AuthorizationStatusDto::Rejected));
        assert!(!authorization_revocable(AuthorizationStatusDto::Consumed));
    }
}
