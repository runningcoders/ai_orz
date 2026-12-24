//! AOP 事件主题（topic）—— 前后端共享的唯一 SSOT
//!
//! 取代原先的 `pkg::aop::EventKind(pub &'static str)`：一个没有闭集约束的裸字符串，
//! 拼错一个字母的后果是「查不到订阅者 → 静默丢弃」（`Registry::publish` 查不到订阅者
//! 时直接 return、连日志都不打）。改为闭合枚举后，后端拼错 topic 变成**编译错误**；
//! 前端 AOP 监控页的筛选也从「手打字符串」变成遍历 [`EventTopic::ALL`] 的下拉。
//!
//! ## 不变量
//! - **一个主题对应一个生产者**（1 topic : 1 producer）；消费者可订阅多个。
//! - 枚举只保证「值合法」，**不保证「只用一次」**——两个生产者声明同一 topic 在类型上
//!   仍然合法，故注册期仍需运行期占用校验。
//!
//! ## 线格式
//! [`EventTopic::as_str`] 与历史字符串基本**逐字一致**（如 `"message.created"`）；
//! 唯一例外是 `TaskStatusChanged`：2026-11-23 从下划线旧串收敛为点分三段式
//! `"task.status.changed"`（AOP 事件只在进程内存流转，无存量数据需要迁移）。
//! 注入事件 JSON 的 `kind` 字段、`AopEventMeta.event_kind`、前端展示全部取同一份
//! 字符串；字符串字面量只在 `as_str` / `parse` 各出现一次，避免两处各写一遍而漂移。
//!
//! ## 严格 / 宽容的分工
//! - **请求侧严格**：查询参数用 `Option<EventTopic>`。
//! - **响应侧保持 `String`**：闭合枚举一旦放进响应，后端新增 topic 而前端未同步重建
//!   就会**整页反序列化失败**。展示层用 [`EventTopic::parse`] 映射标签，`None` 原样显示。

use schemars::generate::SchemaGenerator;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;

/// AOP 事件主题（topic）
///
/// 后端用于事件路由与「消费收尾回调归属」反查，前端用于监控页的筛选项与展示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventTopic {
    /// `message.created`
    MessageCreated,
    /// `agent.settle.requested`
    AgentSettleRequested,
    /// `cron.trigger`
    CronTrigger,
    /// `schedule.changed`（日程配置变更的原始事件，由 domain 发出、派发队列消费）
    ScheduleChanged,
    /// `agent.loop`
    AgentLoop,
    /// `agent.think.round`
    AgentThinkRound,
    /// `agent.think.graph`（思考图骨架：节点 / 阶段 / 边 / 选路）
    AgentThinkGraph,
    /// `agent.think.output`（轮次级思考输出，细节层）
    AgentThinkOutput,
    /// `agent.tool.executed`
    AgentToolExecuted,
    /// `agent.tool.started`（工具调用开始：意图 + 参数，细节层）
    AgentToolStarted,
    /// `agent.cerebellum.decided`（小脑决策摘要）
    AgentCerebellumDecided,
    /// `agent.state.changed`（当前无消费者：P5，见设计稿 §8）
    AgentStateChanged,
    /// `task.status.changed`
    ///
    /// 线格式 2026-11-23 由 `task.status_changed` 收敛为点分三段式：
    /// AOP 事件仅在进程内存中流转（队列 / 统计均不落库），无需存量数据迁移。
    TaskStatusChanged,
    /// `task.dispatched`（任务落库后请求派发 TaskAssignment）
    TaskDispatched,
    /// `organization.changed`
    OrganizationChanged,
    /// `email.inbound.message`
    EmailInboundMessage,
    /// `lark.inbound.message`
    LarkInboundMessage,
    /// `lark.bot.added`（飞书机器人进群 im.chat.member.bot.added_v1）
    LarkBotAdded,
    /// `wechat.inbound.message`
    WechatInboundMessage,
    /// `federation.outbound`
    FederationOutbound,
    /// `federation.inbound.send_task`
    FederationInboundSendTask,
    /// `federation.inbound.other`（兜底 kind，当前无消费者）
    FederationInboundOther,
    /// `a2a.poll.requested`（A2A 轮询生产者派发的认领事件）
    A2aPollRequested,
    /// `memory.terms.written`（记忆沉淀词条落库，供写后认证 + 漂移记账消费）
    MemoryTermsWritten,
    /// `policy.exec`（策略执行裁决：策略名 / 关键摘要 / 结果，转 DuckDB 统计）
    PolicyExec,
    /// `agent.reflex.input`（反射快通道输入，单一输入网关发布）
    AgentReflexInput,
    /// `agent.reflex.output`（反射快通道响应，ReflexHost 发布）
    AgentReflexOutput,
    /// `artifact.created`（标准产物创建事件，产物提供方发布）
    ArtifactCreated,
    /// `artifact.updated`（标准产物更新事件，产物提供方发布）
    ArtifactUpdated,
    /// `skill.created`（技能创建，技能域发布）
    SkillCreated,
    /// `skill.updated`（技能更新：元数据 / 批量文件 / 单文件，技能域发布）
    SkillUpdated,
    /// `skill.deleted`（技能删除，技能域发布）
    SkillDeleted,
}

impl EventTopic {
    /// 全部成员 —— 前端渲染筛选项直接遍历它，不再手打字符串
    pub const ALL: &'static [EventTopic] = &[
        EventTopic::MessageCreated,
        EventTopic::AgentSettleRequested,
        EventTopic::CronTrigger,
        EventTopic::ScheduleChanged,
        EventTopic::AgentLoop,
        EventTopic::AgentThinkRound,
        EventTopic::AgentThinkGraph,
        EventTopic::AgentThinkOutput,
        EventTopic::AgentToolExecuted,
        EventTopic::AgentToolStarted,
        EventTopic::AgentCerebellumDecided,
        EventTopic::AgentStateChanged,
        EventTopic::TaskStatusChanged,
        EventTopic::TaskDispatched,
        EventTopic::OrganizationChanged,
        EventTopic::EmailInboundMessage,
        EventTopic::LarkInboundMessage,
        EventTopic::LarkBotAdded,
        EventTopic::WechatInboundMessage,
        EventTopic::FederationOutbound,
        EventTopic::FederationInboundSendTask,
        EventTopic::FederationInboundOther,
        EventTopic::A2aPollRequested,
        EventTopic::MemoryTermsWritten,
        EventTopic::PolicyExec,
        EventTopic::AgentReflexInput,
        EventTopic::AgentReflexOutput,
        EventTopic::ArtifactCreated,
        EventTopic::ArtifactUpdated,
        EventTopic::SkillCreated,
        EventTopic::SkillUpdated,
        EventTopic::SkillDeleted,
    ];

    /// 线格式：与历史 `EventKind` 的字符串一致
    ///
    /// 例外见 `TaskStatusChanged`（下划线旧串 → 点分三段式，无存量迁移）。
    /// 注入事件 JSON 的 `kind` 字段、`AopEventMeta.event_kind` 都取它。
    pub const fn as_str(&self) -> &'static str {
        match self {
            EventTopic::MessageCreated => "message.created",
            EventTopic::AgentSettleRequested => "agent.settle.requested",
            EventTopic::CronTrigger => "cron.trigger",
            EventTopic::ScheduleChanged => "schedule.changed",
            EventTopic::AgentLoop => "agent.loop",
            EventTopic::AgentThinkRound => "agent.think.round",
            EventTopic::AgentThinkGraph => "agent.think.graph",
            EventTopic::AgentThinkOutput => "agent.think.output",
            EventTopic::AgentToolExecuted => "agent.tool.executed",
            EventTopic::AgentToolStarted => "agent.tool.started",
            EventTopic::AgentCerebellumDecided => "agent.cerebellum.decided",
            EventTopic::AgentStateChanged => "agent.state.changed",
            EventTopic::TaskStatusChanged => "task.status.changed",
            EventTopic::TaskDispatched => "task.dispatched",
            EventTopic::OrganizationChanged => "organization.changed",
            EventTopic::EmailInboundMessage => "email.inbound.message",
            EventTopic::LarkInboundMessage => "lark.inbound.message",
            EventTopic::LarkBotAdded => "lark.bot.added",
            EventTopic::WechatInboundMessage => "wechat.inbound.message",
            EventTopic::FederationOutbound => "federation.outbound",
            EventTopic::FederationInboundSendTask => "federation.inbound.send_task",
            EventTopic::FederationInboundOther => "federation.inbound.other",
            EventTopic::A2aPollRequested => "a2a.poll.requested",
            EventTopic::MemoryTermsWritten => "memory.terms.written",
            EventTopic::PolicyExec => "policy.exec",
            EventTopic::AgentReflexInput => "agent.reflex.input",
            EventTopic::AgentReflexOutput => "agent.reflex.output",
            EventTopic::ArtifactCreated => "artifact.created",
            EventTopic::ArtifactUpdated => "artifact.updated",
            EventTopic::SkillCreated => "skill.created",
            EventTopic::SkillUpdated => "skill.updated",
            EventTopic::SkillDeleted => "skill.deleted",
        }
    }

    /// 反向解析（`AopEventMeta.event_kind` 是 `String`）
    ///
    /// 未知返回 `None` = 无生产者 = ①类纯通知（语义与改造前一致）。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "message.created" => Some(EventTopic::MessageCreated),
            "agent.settle.requested" => Some(EventTopic::AgentSettleRequested),
            "cron.trigger" => Some(EventTopic::CronTrigger),
            "schedule.changed" => Some(EventTopic::ScheduleChanged),
            "agent.loop" => Some(EventTopic::AgentLoop),
            "agent.think.round" => Some(EventTopic::AgentThinkRound),
            "agent.think.graph" => Some(EventTopic::AgentThinkGraph),
            "agent.think.output" => Some(EventTopic::AgentThinkOutput),
            "agent.tool.executed" => Some(EventTopic::AgentToolExecuted),
            "agent.tool.started" => Some(EventTopic::AgentToolStarted),
            "agent.cerebellum.decided" => Some(EventTopic::AgentCerebellumDecided),
            "agent.state.changed" => Some(EventTopic::AgentStateChanged),
            "task.status.changed" => Some(EventTopic::TaskStatusChanged),
            "task.dispatched" => Some(EventTopic::TaskDispatched),
            "organization.changed" => Some(EventTopic::OrganizationChanged),
            "email.inbound.message" => Some(EventTopic::EmailInboundMessage),
            "lark.inbound.message" => Some(EventTopic::LarkInboundMessage),
            "lark.bot.added" => Some(EventTopic::LarkBotAdded),
            "wechat.inbound.message" => Some(EventTopic::WechatInboundMessage),
            "federation.outbound" => Some(EventTopic::FederationOutbound),
            "federation.inbound.send_task" => Some(EventTopic::FederationInboundSendTask),
            "federation.inbound.other" => Some(EventTopic::FederationInboundOther),
            "a2a.poll.requested" => Some(EventTopic::A2aPollRequested),
            "memory.terms.written" => Some(EventTopic::MemoryTermsWritten),
            "policy.exec" => Some(EventTopic::PolicyExec),
            "agent.reflex.input" => Some(EventTopic::AgentReflexInput),
            "agent.reflex.output" => Some(EventTopic::AgentReflexOutput),
            "artifact.created" => Some(EventTopic::ArtifactCreated),
            "artifact.updated" => Some(EventTopic::ArtifactUpdated),
            "skill.created" => Some(EventTopic::SkillCreated),
            "skill.updated" => Some(EventTopic::SkillUpdated),
            "skill.deleted" => Some(EventTopic::SkillDeleted),
            _ => None,
        }
    }
}

impl std::fmt::Display for EventTopic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// 手写 Serialize/Deserialize：复用 as_str()/parse()，保证线格式与字符串字面量同源
// （用 #[serde(rename = ...)] 就得为每个变体再写一遍，两处会漂移）。
impl Serialize for EventTopic {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EventTopic {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EventTopicVisitor;

        impl serde::de::Visitor<'_> for EventTopicVisitor {
            type Value = EventTopic;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a valid AOP event topic string (e.g. \"message.created\")")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<EventTopic, E> {
                EventTopic::parse(v)
                    .ok_or_else(|| E::custom(format!("unknown AOP event topic: {v}")))
            }
        }

        deserializer.deserialize_str(EventTopicVisitor)
    }
}

// 手写 JsonSchema：derive 会按变体名生成 "MessageCreated" 这类枚举值，
// 与真实线格式（点分字符串）不一致；这里直接声明为字符串 + 线格式枚举值。
impl JsonSchema for EventTopic {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("EventTopic")
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        let values: Vec<serde_json::Value> = EventTopic::ALL
            .iter()
            .map(|t| serde_json::Value::String(t.as_str().to_string()))
            .collect();
        // 1.x 的 Schema 是 serde_json::Value 的薄封装，经 Deserialize 构造
        serde_json::from_value(serde_json::json!({
            "type": "string",
            "enum": values,
            "description": "AOP 事件主题（线格式为点分字符串，如 \"message.created\"）"
        }))
        .expect("EventTopic 的 schema 是固定字面量，反序列化必然成功")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// as_str / parse 互为逆运算，且 ALL 与两者一致（防止新增变体时漏改一处）
    #[test]
    fn as_str_and_parse_are_inverse() {
        for topic in EventTopic::ALL {
            assert_eq!(
                EventTopic::parse(topic.as_str()),
                Some(*topic),
                "parse 无法还原 {}",
                topic.as_str()
            );
        }
        assert_eq!(EventTopic::parse("no.such.topic"), None);
        assert_eq!(EventTopic::parse(""), None);
    }

    /// 线格式不得漂移（与历史 EventKind 字符串逐字一致）
    #[test]
    fn wire_format_is_stable() {
        assert_eq!(EventTopic::MessageCreated.as_str(), "message.created");
        assert_eq!(
            EventTopic::AgentSettleRequested.as_str(),
            "agent.settle.requested"
        );
        assert_eq!(EventTopic::CronTrigger.as_str(), "cron.trigger");
        assert_eq!(EventTopic::ScheduleChanged.as_str(), "schedule.changed");
        assert_eq!(
            EventTopic::FederationInboundSendTask.as_str(),
            "federation.inbound.send_task"
        );
        assert_eq!(EventTopic::A2aPollRequested.as_str(), "a2a.poll.requested");
        assert_eq!(EventTopic::LarkBotAdded.as_str(), "lark.bot.added");
        // 命名收敛：禁止回退到下划线旧串
        assert_eq!(
            EventTopic::TaskStatusChanged.as_str(),
            "task.status.changed"
        );
    }

    /// 未知字符串反序列化失败（保护「拼错 → 静默丢弃」不再发生）
    #[test]
    fn deserialize_rejects_unknown_topic() {
        let ok: EventTopic = serde_json::from_value(serde_json::json!("message.created")).unwrap();
        assert_eq!(ok, EventTopic::MessageCreated);
        let err = serde_json::from_value::<EventTopic>(serde_json::json!("message.creted"));
        assert!(err.is_err());
    }
}
