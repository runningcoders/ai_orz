//! 外部消息适配者注册中心
//!
//! 作为基础设施层，提供统一的适配者注册与获取能力。
//! 各渠道 DAL（如 `LarkDalImpl`）在 init 时向注册中心注册自己，
//! producer 层通过注册中心获取适配者，运行适配得到内部消息后投递。
//!
//! 设计原则：
//! - pkg/adapter 不依赖任何 DAO/DAL 层类型（纯基础设施）
//! - 适配者以 `Arc<dyn Any + Send + Sync>` 存储，producer 按渠道 downcast 取用
//! - `AdaptedMessage` 为 owned 转换结果，producer 据此构造 `SendToAgentCommand`

pub mod audio;
pub mod audio_control;
pub mod game;
pub mod message;
pub mod vision;
pub mod vision_wire;

#[cfg(test)]
#[path = "audio_control_tests.rs"]
mod audio_control_tests;

#[cfg(test)]
#[path = "vision_wire_tests.rs"]
mod vision_wire_tests;
use common::enums::ChannelType;
use common::error::{Result, err};
use once_cell::sync::Lazy;
use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

// ==================== 适配结果 ====================

/// 渠道入站附件单文件大小上限（10MB）
///
/// 与运行时视觉注入的单图准入上限（`awakening` 的 `MAX_IMAGE_BYTES`）保持一致：
/// 超过该值的图片即使落库也不会被注入模型，提前在下载侧拒绝可省内存与磁盘。
pub const MAX_INBOUND_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

/// 单条入站消息携带图片数上限（4 张）
///
/// 与运行时视觉注入的「单条 ≤ 4 张」准入一致：图文混排消息（飞书 `post`）
/// 可能一次带很多图，超出部分只下载前 4 张，其余留日志丢弃。
pub const MAX_INBOUND_IMAGES_PER_MESSAGE: usize = 4;

/// 按图片 MIME 给出文件扩展名（不含点；未知类型按 `jpg`）
///
/// 渠道侧拿不到原始文件名，落库前需按真实 MIME 生成带正确扩展名的文件名，
/// 否则附件会以错误扩展名存储（下游按文件名推断类型时失真）。
pub fn image_extension_for_mime(mime_type: &str) -> &'static str {
    match mime_type.split(';').next().unwrap_or_default().trim() {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        _ => "jpg",
    }
}

/// 音频 MIME → 文件扩展名（语音附件命名用）
pub fn audio_extension_for_mime(mime_type: &str) -> &'static str {
    match mime_type.split(';').next().unwrap_or_default().trim() {
        "audio/ogg" => "ogg",
        "audio/webm" => "webm",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/amr" => "amr",
        "audio/silk" => "silk",
        _ => "bin",
    }
}

/// 渠道入站附件（图片等二进制资源）
///
/// 渠道 DAL 完成协议侧下载后填入 [`AdaptedMessage::attachments`]；producer 负责
/// 落库为内部 Attachment 资产，并在入库前把 id 解析成正文协议引用
/// （`[文件名](attachment:id)`），与站内前端同口径。
/// 本结构只承载字节与元数据，不含任何渠道协议字段（保持 pkg 层纯净）。
#[derive(Debug, Clone)]
pub struct AdaptedAttachment {
    /// 原始文件名（渠道未提供时由适配层按 MIME 推断生成）
    pub file_name: String,
    /// MIME 类型（如 `image/jpeg`）
    pub mime_type: String,
    /// 文件字节
    pub bytes: Vec<u8>,
}

/// 渠道入站音频载荷（语音消息：需要耳朵听写，而非直接给大模型看的附件）
///
/// 与 [`AdaptedAttachment`] 的区别是语义而非字节：图片附件落库后由大模型直接
/// 识别；音频字节大模型看不懂，必须先经 `AsrDao::transcribe` 听写成文字。
/// 因此单列一个字段，让 producer 明确「这段要先听写」，并且保留原始字节落库
/// （回放 / 换耳朵重新听写 / 保留语音本质）。
#[derive(Debug, Clone)]
pub struct AdaptedAudio {
    /// 原始文件名（适配层按 MIME + 资源键生成，落库为附件名）
    pub file_name: String,
    /// MIME 类型（如 `audio/opus` / `audio/amr`，决定扩展名与耳朵容器判定）
    pub mime_type: String,
    /// 音频明文字节（渠道侧已解密）
    pub bytes: Vec<u8>,
    /// 平台侧自带转写（如微信 `voice_item.text`）
    ///
    /// 有值时优先使用（零成本、质量高），为空才走 Agent 耳朵听写。
    pub platform_transcript: Option<String>,
}

/// 适配后的内部消息（owned）
///
/// 由各渠道 DAL 的 adapt 方法返回，consumer 据此构造 `SendToAgentCommand`
/// 并调用 `MessageDomain::send_to_agent` 完成发送。
#[derive(Debug, Clone)]
pub struct AdaptedMessage {
    /// 发送者 ID（外部用户在内部系统的映射 ID）
    pub from_id: String,
    /// 发送者角色（外部消息一般为 User）
    pub from_role: common::enums::MessageRole,
    /// 目标 Agent ID
    ///
    /// 渠道已绑定 agent_id 时直接填充；未绑定时为 `None`，由 consumer 层
    /// 通过角色路由策略（如 `feishu_reception` tag）决定。
    pub to_agent_id: Option<String>,
    /// 来源渠道类型（producer 据此组装接待角色档位链；不填会误路由到默认渠道）
    pub channel_type: ChannelType,
    /// 命中的内部渠道 ID（producer 据此读取渠道级入站过滤配置）
    ///
    /// 协议转换阶段已确定归属渠道时填充；无法确定时为 `None`，过滤层按放行降级。
    pub channel_id: Option<String>,
    /// 是否群聊 / 多人会话（私聊不参与群消息触发过滤）
    ///
    /// 由各渠道适配器按平台语义翻译，过滤层不感知具体平台。
    pub is_group: bool,
    /// 是否明确指向本渠道 Agent（@ 机器人、回复机器人等）
    ///
    /// 由适配器判定；平台无法判定归属时填 `true`（放行，避免误吞消息）。
    pub addressed_to_agent: bool,
    /// 消息内容（纯文本）
    pub content: String,
    /// 关联项目 ID（可选）
    pub project_id: Option<String>,
    /// 关联任务 ID（可选）
    pub task_id: Option<String>,
    /// 引用的父消息 ID（可选，支持消息链）
    pub reply_to_id: Option<String>,
    /// 外部渠道入站上下文（渠道无关聚合）
    ///
    /// 承载平台消息 ID、话题 ID、会话 ID 与 @ 提及原始信息。新增渠道或新增
    /// 外部元数据时只扩展 [`common::models::ExternalMessageContext`]，
    /// 无需给本结构逐字段加参数。
    pub external: common::models::ExternalMessageContext,
    /// 渠道入站附件（图片等），由 producer 落库后随文本消息一并投递
    ///
    /// 无附件时为**空 Vec**（不设 `Option`：消费侧遍历即可，无额外分支）。
    pub attachments: Vec<AdaptedAttachment>,
    /// 渠道入站音频（语音消息，需耳朵听写后拼进正文）
    ///
    /// 与 `attachments` 分开：音频字节不直接喂大模型，producer 先转写。
    /// 一条消息最多一段语音（渠道协议语义）：无语音为 `None`。
    pub audio: Option<AdaptedAudio>,
}

// ==================== 注册中心 ====================

/// 适配者注册中心
///
/// 按 `ChannelType` 注册/获取适配者。
/// 适配者以 `Arc<dyn Any + Send + Sync>` 存储，consumer 获取后 downcast 为具体类型。
pub struct AdapterRegistry {
    adapters: RwLock<HashMap<i32, Arc<dyn Any + Send + Sync>>>,
}

impl AdapterRegistry {
    fn new() -> Self {
        Self {
            adapters: RwLock::new(HashMap::new()),
        }
    }

    /// 注册适配者
    ///
    /// `T` 是具体 DAL 类型（如 `LarkDalImpl`）。
    /// 重复注册同一渠道会返回 `Conflict` 错误。
    pub fn register<T>(&self, channel_type: ChannelType, adapter: Arc<T>) -> Result<()>
    where
        T: Any + Send + Sync + 'static,
    {
        let mut map = self
            .adapters
            .write()
            .map_err(|e| err!(Internal, "adapter registry lock poisoned: {}", e))?;
        let key = channel_type.into();
        if map.contains_key(&key) {
            return Err(err!(
                Conflict,
                "adapter already registered for channel {:?}",
                channel_type
            ));
        }
        map.insert(key, adapter as Arc<dyn Any + Send + Sync>);
        Ok(())
    }

    /// 获取适配者（按具体类型 downcast）
    ///
    /// 返回 `Arc<T>`，类型不匹配返回 `None`。
    pub fn get<T>(&self, channel_type: ChannelType) -> Option<Arc<T>>
    where
        T: Any + Send + Sync + 'static,
    {
        let map = self.adapters.read().ok()?;
        let any = map.get(&i32::from(channel_type))?.clone();
        any.downcast::<T>().ok()
    }

    /// 是否已注册某渠道适配者
    pub fn has(&self, channel_type: ChannelType) -> bool {
        self.adapters
            .read()
            .map(|m| m.contains_key(&i32::from(channel_type)))
            .unwrap_or(false)
    }
}

// ==================== 全局单例 ====================

static REGISTRY: Lazy<AdapterRegistry> = Lazy::new(AdapterRegistry::new);

/// 获取全局注册中心
pub fn registry() -> &'static AdapterRegistry {
    &REGISTRY
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeAdapter {
        name: String,
    }

    #[test]
    fn test_register_and_get() {
        let reg = AdapterRegistry::new();
        let adapter = Arc::new(FakeAdapter {
            name: "lark".to_string(),
        });
        reg.register(ChannelType::Lark, adapter).unwrap();

        let got = reg.get::<FakeAdapter>(ChannelType::Lark).unwrap();
        assert_eq!(got.name, "lark");
    }

    #[test]
    fn test_duplicate_register_returns_conflict() {
        let reg = AdapterRegistry::new();
        let a1 = Arc::new(FakeAdapter {
            name: "a1".to_string(),
        });
        let a2 = Arc::new(FakeAdapter {
            name: "a2".to_string(),
        });
        reg.register(ChannelType::Lark, a1).unwrap();
        let result = reg.register(ChannelType::Lark, a2);
        assert!(result.is_err());
    }

    #[test]
    fn test_get_wrong_type_returns_none() {
        let reg = AdapterRegistry::new();
        let adapter = Arc::new(FakeAdapter {
            name: "lark".to_string(),
        });
        reg.register(ChannelType::Lark, adapter).unwrap();

        struct OtherAdapter;
        assert!(reg.get::<OtherAdapter>(ChannelType::Lark).is_none());
    }

    #[test]
    fn test_get_unregistered_returns_none() {
        let reg = AdapterRegistry::new();
        assert!(reg.get::<FakeAdapter>(ChannelType::Wechat).is_none());
        assert!(!reg.has(ChannelType::Wechat));
    }
}
