//! Message channel related enums

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
#[cfg(feature = "sqlx")]
use sqlx::Type;
use std::fmt;

/// Channel type (推送渠道类型)
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(type_name = "INTEGER"))]
pub enum ChannelType {
    /// 飞书
    #[default]
    Lark = 0,
    /// 微信
    Wechat = 1,
    /// Slack
    Slack = 2,
    /// 邮件
    Email = 3,
    /// 通用 Webhook
    Webhook = 4,
    /// A2A 协议回调
    A2aCallback = 5,
}

impl From<i32> for ChannelType {
    fn from(v: i32) -> Self {
        match v {
            0 => ChannelType::Lark,
            1 => ChannelType::Wechat,
            2 => ChannelType::Slack,
            3 => ChannelType::Email,
            4 => ChannelType::Webhook,
            5 => ChannelType::A2aCallback,
            _ => ChannelType::default(),
        }
    }
}

impl ChannelType {
    /// Convert from i32
    pub fn from_i32(v: i32) -> Self {
        v.into()
    }

    /// Convert to i32
    pub fn to_i32(&self) -> i32 {
        (*self).into()
    }
}

impl From<ChannelType> for i32 {
    fn from(r: ChannelType) -> i32 {
        r as i32
    }
}

impl ChannelType {
    /// 是否支持「项目群投影」：把站内 Agent↔Agent 消息镜像一份到 IM 群做展示。
    ///
    /// 口径：只纳入「群聊形态 + 已接入站 `external_key` 去重配套」的 IM 渠道——
    /// 投影消息回灌时靠 external_key 命中原消息去重，否则会二次唤醒 Agent。
    /// - Lark / Wechat：群聊 + 入站去重已接入 ⇒ 可投影。
    /// - Slack：虽是 IM，但入站尚未接入 external_key 去重，投影会引入重复唤醒风险；
    ///   待补齐配套后再纳入。
    /// - Email / Webhook / A2aCallback：点对点邮件 / 系统对接端点，非群聊展示渠道，不投影。
    ///
    /// 这是投影渠道范围的唯一判定点：新增 IM 渠道只需在此登记，业务代码不写死类型列表。
    pub fn supports_group_projection(&self) -> bool {
        matches!(self, ChannelType::Lark | ChannelType::Wechat)
    }

    /// Get channel type name as string
    pub fn as_str(&self) -> &'static str {
        match self {
            ChannelType::Lark => "lark",
            ChannelType::Wechat => "wechat",
            ChannelType::Slack => "slack",
            ChannelType::Email => "email",
            ChannelType::Webhook => "webhook",
            ChannelType::A2aCallback => "a2a_callback",
        }
    }
}

impl fmt::Display for ChannelType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// 渠道状态
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(type_name = "INTEGER"))]
pub enum ChannelStatus {
    /// 已删除（软删除）
    Deleted = 0,
    /// 活跃
    #[default]
    Active = 1,
    /// 已禁用
    Disabled = 2,
}

impl From<i32> for ChannelStatus {
    fn from(v: i32) -> Self {
        match v {
            1 => ChannelStatus::Active,
            2 => ChannelStatus::Disabled,
            _ => ChannelStatus::Deleted,
        }
    }
}

impl From<ChannelStatus> for i32 {
    fn from(r: ChannelStatus) -> i32 {
        r as i32
    }
}

impl fmt::Display for ChannelStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChannelStatus::Deleted => write!(f, "deleted"),
            ChannelStatus::Active => write!(f, "active"),
            ChannelStatus::Disabled => write!(f, "disabled"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 锁定项目群投影的渠道白名单口径：新增 IM 渠道且接入站去重配套后，须显式在此登记。
    #[test]
    fn group_projection_only_supports_dedup_ready_im_channels() {
        assert!(ChannelType::Lark.supports_group_projection());
        assert!(ChannelType::Wechat.supports_group_projection());
        assert!(
            !ChannelType::Slack.supports_group_projection(),
            "Slack 入站未接 external_key 去重，纳入会导致投影回灌二次唤醒"
        );
        assert!(!ChannelType::Email.supports_group_projection());
        assert!(!ChannelType::Webhook.supports_group_projection());
        assert!(!ChannelType::A2aCallback.supports_group_projection());
    }
}
