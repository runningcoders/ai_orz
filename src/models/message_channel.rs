//! MessageChannel 实体
//!
//! 对应 SQL 建表语句：`migrations/20260508000000_message_channels.sql`
//!
//! 消息渠道配置：
//! - 支持为用户绑定多个推送渠道
//! - 支持为特定 Agent 绑定专用渠道
//!
//! MessageChannel 持久化对象和完整实体

use common::constants::utils;
use common::enums::{ChannelStatus, ChannelType};
use common::error::{Result, err};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use sqlx::types::Json;
use std::collections::HashMap;

/// MessageChannel 业务实体
#[derive(Debug, Clone)]
pub struct MessageChannel {
    /// 底层持久化对象
    pub po: MessageChannelPo,
}

impl MessageChannel {
    /// 从 Po 创建 MessageChannel
    pub fn from_po(po: MessageChannelPo) -> Self {
        Self { po }
    }

    /// 转换为 Po
    pub fn into_po(self) -> MessageChannelPo {
        self.po
    }

    /// 获取渠道 ID
    pub fn id(&self) -> &str {
        self.po.id.as_str()
    }

    /// 获取用户 ID
    pub fn user_id(&self) -> &str {
        self.po.user_id.as_str()
    }

    /// 获取 Agent ID（如果有）
    pub fn agent_id(&self) -> Option<&str> {
        self.po.agent_id.as_deref()
    }

    /// 获取渠道类型
    pub fn channel_type(&self) -> ChannelType {
        self.po.channel_type
    }

    /// 获取消息范围（项目 ID；`None` = 所有项目）
    pub fn scope_project(&self) -> Option<&str> {
        self.po.scope_project.as_deref()
    }

    /// 获取渠道状态
    pub fn status(&self) -> ChannelStatus {
        self.po.status
    }

    /// 是否启用
    pub fn is_enabled(&self) -> bool {
        matches!(self.po.status, ChannelStatus::Active)
    }

    /// 当前状态下允许通过状态更新 Action 切换到的目标状态。
    ///
    /// `Deleted` 是删除 Action 的结果，不允许通过普通状态更新产生；
    /// 已删除渠道为终态，不再提供可切换状态。
    pub fn available_statuses(&self) -> Vec<ChannelStatus> {
        match self.po.status {
            ChannelStatus::Active => vec![ChannelStatus::Active, ChannelStatus::Disabled],
            ChannelStatus::Disabled => vec![ChannelStatus::Disabled, ChannelStatus::Active],
            ChannelStatus::Deleted => vec![],
        }
    }

    /// 判断是否允许通过状态更新 Action 切换到目标状态。
    pub fn can_transition_to(&self, target: ChannelStatus) -> bool {
        self.available_statuses().contains(&target)
    }

    /// 切换渠道状态。
    ///
    /// 只处理依赖自身字段即可判断的简单状态迁移；如果未来规则涉及 Agent 绑定、
    /// 权限、套餐或连通性测试结果，应上移到 Domain service 编排。
    pub fn transition_status(
        &mut self,
        target: ChannelStatus,
        modified_by: impl Into<String>,
    ) -> Result<()> {
        if !self.can_transition_to(target) {
            return Err(err!(
                InvalidRequest,
                "MessageChannel {} cannot transition from {:?} to {:?}",
                self.po.id,
                self.po.status,
                target
            ));
        }

        self.po.status = target;
        self.po.modified_by = modified_by.into();
        self.po.updated_at = utils::current_timestamp_ms();
        Ok(())
    }

    /// 获取配置
    pub fn config(&self) -> &ChannelConfig {
        &self.po.config_json.0
    }
}

/// MessageChannelPo 持久化对象
#[derive(Debug, Clone, Serialize, Deserialize, FromRow, Default, derive_builder::Builder)]
#[builder(setter(into), default)]
pub struct MessageChannelPo {
    /// 渠道 ID
    pub id: String,
    /// 组织 ID（多租户隔离）
    pub org_id: String,
    /// 绑定的用户 ID
    pub user_id: String,
    /// 关联的 Agent ID（NULL 表示用户全局默认渠道，不绑定特定 Agent）
    pub agent_id: Option<String>,
    /// 渠道类型
    pub channel_type: ChannelType,
    /// 用户自定义的渠道名称（便于区分多个同类型渠道）
    pub channel_name: String,
    /// Webhook 地址（飞书、Slack、通用 Webhook 等使用）
    pub webhook_url: Option<String>,
    /// 访问 Token（需要鉴权的渠道）
    pub access_token: Option<String>,
    /// 签名密钥/Secret
    pub secret: Option<String>,
    /// 扩展配置 JSON（各渠道的详细配置）
    pub config_json: Json<ChannelConfig>,
    /// 渠道状态
    pub status: ChannelStatus,
    /// 消息范围：项目 ID（NULL=所有项目，非空=仅该项目）
    pub scope_project: Option<String>,
    /// 最后成功推送的时间戳（毫秒）
    pub last_pushed_at: Option<i64>,
    /// 最后一次推送的错误信息
    pub last_error: Option<String>,
    /// 入站运行状态（common::models::InboundState 的 JSON 序列化：动态游标 + 动态会话；
    /// 与 config_json 物理隔离，由轮询循环独占写）
    pub inbound_state: Option<String>,
    /// 创建人 ID
    pub created_by: String,
    /// 最后修改人 ID
    pub modified_by: String,
    /// 创建时间戳（毫秒）
    pub created_at: i64,
    /// 更新时间戳（毫秒）
    pub updated_at: i64,
}

impl MessageChannelPo {
    /// 创建新的 MessageChannelPo
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        org_id: String,
        user_id: String,
        agent_id: Option<String>,
        channel_type: ChannelType,
        channel_name: String,
        webhook_url: Option<String>,
        access_token: Option<String>,
        secret: Option<String>,
        config: ChannelConfig,
        created_by: String,
    ) -> Self {
        let now = utils::current_timestamp_ms();
        Self {
            id,
            org_id,
            user_id,
            agent_id,
            channel_type,
            channel_name,
            webhook_url,
            access_token,
            secret,
            config_json: Json(config),
            status: ChannelStatus::Active,
            scope_project: None,
            last_pushed_at: None,
            last_error: None,
            inbound_state: None,
            created_by: created_by.clone(),
            modified_by: created_by,
            created_at: now,
            updated_at: now,
        }
    }
}

/// 渠道配置结构体（对应 config_json 字段）
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ChannelConfig {
    // 飞书配置
    /// 飞书凭证引用 ID（指向 user_credentials 表凭证行 ID）
    ///
    /// 飞书应用凭证为用户级资产，渠道仅存引用；解析时按 ID 查凭证行（kind=LarkApp）
    pub lark_credential_id: Option<String>,
    /// 飞书身份模式（auto/bot/user，缺省 auto，落 lark-cli config default-as）
    pub lark_identity_mode: Option<String>,
    /// 飞书用户 Open ID（渠道归属用户的飞书标识）
    ///
    /// 用于私信接入场景：管理员预先创建 User + MessageChannel，
    /// 将用户的飞书 open_id 绑定到渠道，事件到达时按 open_id 查找渠道与归属用户。
    pub lark_open_id: Option<String>,
    /// 飞书用户名称（便于日志和展示，可选）
    pub lark_user_name: Option<String>,
    /// 飞书应用机器人自身 open_id（群聊 @ 识别用）
    ///
    /// 群消息的 `mentions[]` 里被 @ 的机器人 open_id 与此值匹配时，
    /// 映射到本渠道绑定的 agent_id 并替换为内部提及协议。
    /// 由创建/更新渠道时调用 `GET /open-apis/bot/v3/info` 自动回填。
    pub lark_bot_open_id: Option<String>,
    /// 群消息触发策略（`mention` 缺省 / `all` / `prefix`）
    ///
    /// 渠道无关：由统一入站过滤层（producer）读取，未来其他渠道同样生效。
    /// - `mention`：仅处理明确指向本渠道 Agent 的消息（平台默认只推送这类消息）
    /// - `all`：处理群内全部消息，先经小脑判断是否需要 Agent 回复
    /// - `prefix`：仅处理以 `group_trigger_prefix` 开头的群消息
    ///
    /// 私聊消息不受该策略影响，恒处理。
    pub group_trigger: Option<String>,
    /// `prefix` 策略的触发前缀（如 `/ai`；为空时按 `mention` 处理）
    pub group_trigger_prefix: Option<String>,
    /// 群消息小脑判定超时（毫秒；缺省 1000，读取时收敛到 200~5000）
    ///
    /// 仅 `all` 策略使用；渠道无关，由统一入站过滤层消费。
    pub group_trigger_timeout_ms: Option<u64>,
    /// 入站回执策略（`off` / `judged` 缺省）
    ///
    /// 渠道无关：飞书落为消息表情，微信落为一次性 typing。共三种语义：
    /// - 确定处理 → 「处理中」表情（不受策略约束）
    /// - 判过不相关 → 「看到了」表情
    /// - 无法判定（小脑降级，按不处理）→ 「疑惑」表情
    ///
    /// - `off`：不发送后两种「看到了但不处理」回执
    /// - `judged`（缺省）：两种情况分别按其语义发送
    ///
    /// 说明：显式 @ 的消息是硬触发、永不经过小脑，因此不会产生后两种回执，
    /// 也就无需「只对 @ 消息发回执」这类交叉语义。
    pub receipt_mode: Option<String>,
    /// 「确定处理」时轮换使用的表情（飞书；空数组=关闭处理回执）
    ///
    /// 缺省按 [`DEFAULT_PROCESSING_RECEIPT_EMOJIS`] 轮换。
    pub receipt_processing_emojis: Option<Vec<String>>,
    /// 「看到了但不处理」时轮换使用的表情（飞书；空数组=关闭该回执）
    ///
    /// 缺省按 [`DEFAULT_SKIPPED_RECEIPT_EMOJIS`] 轮换。
    pub receipt_skipped_emojis: Option<Vec<String>>,
    /// 「无法判定、默认不处理」时轮换使用的表情（飞书；空数组=关闭该回执）
    ///
    /// 缺省按 [`DEFAULT_UNDETERMINED_RECEIPT_EMOJIS`] 轮换。
    pub receipt_undetermined_emojis: Option<Vec<String>>,
    /// 微信收到消息后是否发送一次性 typing（缺省 true）
    pub wechat_typing_enabled: Option<bool>,
    /// 是否监听该应用的飞书入站私信（缺省视为 true）
    ///
    /// 关闭后渠道仅用于出站推送与 lark_cli 工具身份，不建立 WS 长连接。
    pub lark_listen_inbound: Option<bool>,

    // 微信（iLink）配置
    /// iLink 凭证引用 ID（指向 user_credentials 表凭证行；扫码登录成功后在凭据页取得）
    ///
    /// 长期凭证（bot_token）不进 config_json，走独立凭据表；渠道仅存引用，
    /// 运行时按 ID 解析（对齐 lark_credential_id 引用模式，见设计文档 §5.7）
    pub wechat_credential_id: Option<String>,
    /// 是否建立 iLink 长轮询（缺省 true，对齐 lark_listen_inbound）
    pub wechat_listen_inbound: Option<bool>,
    /// 对端微信用户标识（= 入站消息 from_user_id，稳定不常变；
    /// 首次入站自动回填，无需手填）
    pub wechat_peer_id: Option<String>,

    // 邮件配置（引用模式：SMTP/IMAP 参数与密码全部收敛进 EmailBot 凭证 detail）
    /// 邮箱机器人凭证引用 ID（指向 user_credentials 表凭证行，kind=EmailBot）
    ///
    /// 渠道仅存引用 + 对端地址，运行时按 ID 从凭据表解析 SMTP 连接参数
    /// （对齐 lark_credential_id / wechat_credential_id 引用模式）
    pub email_credential_id: Option<String>,
    /// 对端收件邮箱（用户对话框邮箱，出站推送目标 + 入站二维路由匹配键）
    pub email_to_address: Option<String>,
    /// 是否监听该渠道的邮件入站（缺省 true，对齐 lark/wechat listen_inbound）
    ///
    /// 关闭后渠道仅用于出站推送；共享同一代理邮箱的其他渠道入站不受影响。
    pub email_listen_inbound: Option<bool>,

    // Slack 配置
    /// Slack Bot Token
    pub slack_bot_token: Option<String>,
    /// Slack 频道 ID
    pub slack_channel_id: Option<String>,

    // 通用 Webhook 配置
    /// HTTP 方法（GET / POST / PUT 等）
    pub webhook_method: Option<String>,
    /// HTTP 请求头
    pub webhook_headers: Option<HashMap<String, String>>,
    /// 请求体模板（支持占位符替换）
    pub webhook_body_template: Option<String>,

    // 其他扩展字段
    pub extra: Option<HashMap<String, String>>,
}

/// 「确定处理」时的默认表情轮换集合（飞书）
///
/// 全部是「已接下 / 正在处理」语义，不暗示完成：
/// `OnIt` 在做了、`OneSecond` 稍等、`Typing` 正在输入、`SALUTE` 收到。
pub const DEFAULT_PROCESSING_RECEIPT_EMOJIS: &[&str] = &["OnIt", "OneSecond", "Typing", "SALUTE"];

/// 「看到了但不处理」时的默认表情轮换集合（飞书）
///
/// 全部是中性「已看到」语义，不带情绪：
/// `Get` get 到了、`StatusReading` 已看到、`GLANCE` 看一眼。
pub const DEFAULT_SKIPPED_RECEIPT_EMOJIS: &[&str] = &["Get", "StatusReading", "GLANCE"];

/// 「无法判定、默认不处理」时的默认表情轮换集合（飞书）
///
/// 传达「看到了，但没把握 / 在琢磨」的疑惑感：
/// `THINKING` 思考、`DIZZY` 有点懵、`WHAT` 什么？
pub const DEFAULT_UNDETERMINED_RECEIPT_EMOJIS: &[&str] = &["THINKING", "DIZZY", "WHAT"];

/// 入站回执策略（从 `ChannelConfig.receipt_mode` 解析；只约束「看到了但不处理」两类回执）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptMode {
    /// 不发送「看到了但不处理」回执（判过不相关 / 无法判定都不发）
    Off,
    /// 按语义分别发送「看到了」与「疑惑」回执（缺省）
    Judged,
}

impl ReceiptMode {
    /// 解析配置字符串；未知值按缺省 `judged` 处理（fail-open，不阻断入站）
    ///
    /// 历史值 `addressed` / `all` / `always` 一律归一到 `judged`：显式 @ 已是硬触发，
    /// 不存在「只对 @ 消息发回执」的独立语义。
    pub fn from_config(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("off") | Some("none") | Some("false") => Self::Off,
            _ => Self::Judged,
        }
    }
}

impl ChannelConfig {
    /// 回执策略（缺省 `judged`）
    pub fn receipt_mode(&self) -> ReceiptMode {
        ReceiptMode::from_config(self.receipt_mode.as_deref())
    }

    /// 「确定处理」表情轮换集合
    ///
    /// `None` → 默认集合；`Some(空)` → 关闭处理回执；其他值去掉空白项后原样使用。
    pub fn processing_receipt_emojis(&self) -> Vec<String> {
        normalize_emojis(
            self.receipt_processing_emojis.as_deref(),
            DEFAULT_PROCESSING_RECEIPT_EMOJIS,
        )
    }

    /// 「看到了但不处理」表情轮换集合
    ///
    /// `None` → 默认集合；`Some(空)` → 关闭该回执；其他值去掉空白项后原样使用。
    pub fn skipped_receipt_emojis(&self) -> Vec<String> {
        normalize_emojis(
            self.receipt_skipped_emojis.as_deref(),
            DEFAULT_SKIPPED_RECEIPT_EMOJIS,
        )
    }

    /// 「无法判定、默认不处理」表情轮换集合
    ///
    /// `None` → 默认集合；`Some(空)` → 关闭该回执；其他值去掉空白项后原样使用。
    pub fn undetermined_receipt_emojis(&self) -> Vec<String> {
        normalize_emojis(
            self.receipt_undetermined_emojis.as_deref(),
            DEFAULT_UNDETERMINED_RECEIPT_EMOJIS,
        )
    }

    /// 微信入站 typing 是否开启（缺省 true）
    pub fn wechat_typing_enabled(&self) -> bool {
        self.wechat_typing_enabled.unwrap_or(true)
    }
}

/// 表情列表归一化：`None` 取默认值，`Some` 去空白/空项（保留“显式空 = 关闭”语义）
fn normalize_emojis(configured: Option<&[String]>, defaults: &[&str]) -> Vec<String> {
    match configured {
        None => defaults.iter().map(|s| s.to_string()).collect(),
        Some(list) => list
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    }
}

#[cfg(test)]
#[path = "message_channel_tests.rs"]
mod message_channel_tests;
