//! Message related enums

use serde::{Deserialize, Serialize};
#[cfg(feature = "sqlx")]
use sqlx::Type;

/// Message role (谁发送的消息)
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(type_name = "INTEGER"))]
pub enum MessageRole {
    /// User (用户发送)
    #[default]
    User = 0,
    /// Agent (AI 代理发送)
    Agent = 1,
    /// System (系统消息)
    System = 2,
}

impl From<i32> for MessageRole {
    fn from(v: i32) -> Self {
        match v {
            0 => MessageRole::User,
            1 => MessageRole::Agent,
            2 => MessageRole::System,
            _ => MessageRole::default(),
        }
    }
}

impl MessageRole {
    /// Convert from i32
    pub fn from_i32(v: i32) -> Self {
        v.into()
    }

    /// Convert to i32
    pub fn to_i32(&self) -> i32 {
        (*self).into()
    }
}

impl From<MessageRole> for i32 {
    fn from(r: MessageRole) -> i32 {
        r as i32
    }
}

impl From<i64> for MessageRole {
    fn from(v: i64) -> Self {
        (v as i32).into()
    }
}

/// Message type (消息类型)
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(type_name = "INTEGER"))]
pub enum MessageType {
    /// Text (纯文本)
    #[default]
    Text = 0,
    /// Image (图片)
    Image = 1,
    /// File (文件)
    File = 2,
    /// Audio (音频 / 语音消息)
    ///
    /// **语音消息是一等类型，不归一为 `Mixed`**：播放交互与普通混排正文完全不同，
    /// 前端按本类型走专用语音气泡（原生音频播放器 + 附件摘要图注），不能落进附件占位/混排
    /// Markdown 渲染。
    ///
    /// 存储契约（`content` + 音频附件 `description`）：
    /// - 新形态（入站 / 站内语音）：音频上传为附件，消息 `content` 为音频附件引用
    ///   `[文件名](attachment:id)`（**第一个 `attachment` 引用即语音音频文件**）+ 可选附言；
    ///   发送/入站**不自动 ASR**。仅渠道自带转写时 `content` 前置 `[语音转写] …` 且转写写入
    ///   附件 `description`（与图片摘要同字段，`description_source=asr`）；其余由 Agent 需要时
    ///   调用 `listen_audio` 工具按需转写并回写附件 `description`。
    /// - 历史存量：`content` = 附件 id，`file_type = Audio` 且 `file_meta` 带名称 / MIME /
    ///   大小（无转写文字）。
    /// - 站内输入框录音发送（`SendMessageToAgentParams.voice_message=true`）同样按本类型
    ///   落库：一条语音消息**只能有一个语音附件**（投递域校验 `attachment_ids` 恰好 1 项且
    ///   该附件为 `FileType::Audio`、正文恰好 1 个音频引用），不归一为 `Mixed`；前端录制最长
    ///   60 秒。
    Audio = 3,
    /// Video (视频)
    Video = 4,
    /// ToolCallRequest (工具调用请求，Agent→System)
    ToolCallRequest = 5,
    /// ToolCallResult (工具调用结果，System→Agent)
    ToolCallResult = 6,
    /// ConfirmRequest (用户确认请求，Agent→User)
    ConfirmRequest = 7,
    /// ConfirmResponse (用户确认回复，User→Agent)
    ConfirmResponse = 8,
    /// TaskAssignment (任务分配通知，System/User/Agent→Agent)
    TaskAssignment = 9,
    /// 任务调度通知（System→Agent，任务状态变更触发）
    TaskDispatchNotification = 10,
    /// 项目跟进通知（System→Agent，定时补偿触发）
    ProjectFollowupNotification = 11,
    /// Agent 知会通知（Agent→Agent，声明无需回复来源方，防协作乒乓）
    AgentNotify = 12,
    /// 混排消息（content 为多资源混排协议文本）
    ///
    /// 生产写入路径：站内发送带附件、渠道入站的图文消息（飞书富文本 `post`、
    /// 微信图片）——附件统一以 `[文件名](attachment:id)` 引用并入**请求正文**，
    /// 投递域按正文含资源引用把 `Text` 归一升级为本值（知会语义不升级）。
    /// 读取侧从正文解析引用即可，没有独立附件消息，也没有专用的附件字段。
    ///
    /// ⚠️ 仅用于「真正的混排」：文本 + 资源引用（图文、文本里夹一段 mp3 附件 + 提示词等）。
    /// 纯语音消息（哪怕正文里存了转写文字）仍用 [`MessageType::Audio`]，不升级为本值。
    Mixed = 13,
    /// 任务完成回执（动作伴生消息：任务状态置 Completed 后由 AOP 派发）
    ///
    /// ⚠️ 这是**动作结果载体**，不是载荷形态：`TaskAssignment` 对应「派发」动作，
    /// 本值对应「完成」动作。消费者据它决定交付分发（结果回归属用户 + 知会
    /// 发起者 / 项目 Owner），不要把它当普通 Text 降级渲染。
    /// 与 `TaskDispatchNotification(10)` 的区别：10 是「项目层调度知会」，
    /// 本值是「任务层完成回执」，两者作用域与去重口径都不同。
    TaskCompleted = 14,
    /// 任务待验收知会（动作伴生消息：执行人提交后由 AOP 派发给项目 Owner）
    ///
    /// ⚠️ 与 `TaskCompleted` 严格分工：14 是「验收通过后的交付回执」，本值是
    /// 「请负责人验收」的请求。只有 14 会伴随 DAG 后继补发与归属用户交付。
    TaskPendingReview = 15,
    /// 日程触发通知（System→Agent，定时日程到点唤醒执行 / System→User 用户提醒）
    ///
    /// ⚠️ 数值 16：15 已被 `TaskPendingReview` 占用（前端常量与滞留重投白名单
    /// 均依赖它），不能复用；`TaskAssignment(9)` 会误触任务门闩
    /// （`applies_task_scope_gates`），故独立开值。
    ScheduleTrigger = 16,
}

impl From<i32> for MessageType {
    fn from(v: i32) -> Self {
        match v {
            0 => MessageType::Text,
            1 => MessageType::Image,
            2 => MessageType::File,
            3 => MessageType::Audio,
            4 => MessageType::Video,
            5 => MessageType::ToolCallRequest,
            6 => MessageType::ToolCallResult,
            7 => MessageType::ConfirmRequest,
            8 => MessageType::ConfirmResponse,
            9 => MessageType::TaskAssignment,
            10 => MessageType::TaskDispatchNotification,
            11 => MessageType::ProjectFollowupNotification,
            12 => MessageType::AgentNotify,
            13 => MessageType::Mixed,
            14 => MessageType::TaskCompleted,
            15 => MessageType::TaskPendingReview,
            16 => MessageType::ScheduleTrigger,
            // ⚠️ 口径分裂已知：这里未知值静默落 `Default`(Text)，而 DAO 侧
            // `sqlx::Type` decode 对同一未知值会**报错**。新增变体必须同时补
            // 上面这一行，否则消息在一条路径变 Text、另一条路径炸库。
            _ => MessageType::default(),
        }
    }
}

impl MessageType {
    /// Convert from i32
    pub fn from_i32(v: i32) -> Self {
        v.into()
    }

    /// Convert to i32
    pub fn to_i32(&self) -> i32 {
        (*self).into()
    }
}

impl From<MessageType> for i32 {
    fn from(t: MessageType) -> i32 {
        t as i32
    }
}

impl From<i64> for MessageType {
    fn from(v: i64) -> Self {
        (v as i32).into()
    }
}

/// Message status (处理状态，用于事件总线恢复)
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(type_name = "INTEGER"))]
pub enum MessageStatus {
    /// Recalled (已撤回，逻辑删除，不再显示和处理)
    Recalled = 0,
    /// Pending (待处理)
    #[default]
    Pending = 1,
    /// Processing (处理中)
    Processing = 2,
    /// Processed (处理完成)
    Processed = 3,
    /// Failed (处理失败)
    Failed = 4,
    /// Cancelled (用户取消思考，终态·照常展示；视同已处理，≠ Recalled 的「不展示」)
    ///
    /// 判别值 5 为**末尾追加**（0..=4 已落库，禁止插中间）。
    Cancelled = 5,
}

impl From<i32> for MessageStatus {
    fn from(v: i32) -> Self {
        match v {
            0 => MessageStatus::Recalled,
            1 => MessageStatus::Pending,
            2 => MessageStatus::Processing,
            3 => MessageStatus::Processed,
            4 => MessageStatus::Failed,
            5 => MessageStatus::Cancelled,
            _ => MessageStatus::default(),
        }
    }
}

impl MessageStatus {
    /// Convert from i32
    pub fn from_i32(v: i32) -> Self {
        v.into()
    }

    /// Convert to i32
    pub fn to_i32(&self) -> i32 {
        (*self).into()
    }

    /// 是否「未完成」：`Pending`（没人领走）或 `Processing`（已被领走、正在跑）
    ///
    /// ⚠️⚠️ **这个判据有两个相反的用途，混用会静默丢是哪一边：**
    ///
    /// | 用途 | 应该用 | 判错方向的后果 |
    /// |---|---|---|
    /// | **去重**（该 Agent / 项目是否已有在途消息） | `is_unfinished()` | 只看 `Pending` ⇒ 正在跑的那条不算「在途」⇒ 重复派发同一任务 |
    /// | **重投**（哪些消息「没人管、要捞回来」） | 仅 `Pending` | 误用 `is_unfinished()` ⇒ 把正在跑的会话又投递一遍，同一条消息并发消费两次 |
    ///
    /// 一句话记法：**去重要「宽」（在飞也算有了），重投要「窄」（只捡没人管的）。**
    pub fn is_unfinished(&self) -> bool {
        matches!(self, MessageStatus::Pending | MessageStatus::Processing)
    }

    /// 是否终态：一旦到达就不该再被任何生命周期回调覆盖（`Recalled` / `Processed` / `Cancelled`）
    ///
    /// ⚠️ `Failed` **不在终态里**：它是可重投的中间态（重投成功后仍会走到 `Processed`）。
    /// 把它误判成终态会让失败消息永久卡死。
    ///
    /// `Cancelled` 是终态：用户取消唤醒后该批消息**不再回到 Pending**（重开靠用户新消息），
    /// 也不得被 `on_started` / `on_failed` / `on_consumed` 这些生命周期回调覆盖成
    /// `Processing` / `Pending` / `Processed`（否则「已取消」痕迹会被抹掉、消息会被复活重投）。
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            MessageStatus::Recalled | MessageStatus::Processed | MessageStatus::Cancelled
        )
    }
}

impl From<MessageStatus> for i32 {
    fn from(s: MessageStatus) -> i32 {
        s as i32
    }
}

impl From<i64> for MessageStatus {
    fn from(v: i64) -> Self {
        (v as i32).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 锁住「去重要宽、重投要窄」这组相反口径 —— 两者搞反都会静默出错：
    /// 去重错 ⇒ 重复派发同一任务；重投错 ⇒ 同一条消息被并发消费两次。
    #[test]
    fn unfinished_covers_both_queued_and_inflight() {
        assert!(MessageStatus::Pending.is_unfinished());
        assert!(MessageStatus::Processing.is_unfinished());

        assert!(!MessageStatus::Processed.is_unfinished());
        assert!(!MessageStatus::Recalled.is_unfinished());
        // Failed 是可被重投的中间态，不在「未完成」里 —— 它由别的路径兜
        assert!(!MessageStatus::Failed.is_unfinished());
        // Cancelled 是终态：取消后不再算「未完成」，重开靠用户新消息（不是靠它自己还挂着）
        assert!(!MessageStatus::Cancelled.is_unfinished());
    }

    #[test]
    fn failed_is_not_terminal_so_it_can_be_retried() {
        assert!(MessageStatus::Processed.is_terminal());
        assert!(MessageStatus::Recalled.is_terminal());
        assert!(!MessageStatus::Failed.is_terminal());
        assert!(!MessageStatus::Pending.is_terminal());
        assert!(!MessageStatus::Processing.is_terminal());
    }

    /// `Cancelled` 是终态：生命周期回调不得把它覆盖成 Processing / Pending / Processed
    #[test]
    fn cancelled_is_terminal() {
        assert!(MessageStatus::Cancelled.is_terminal());
    }

    /// 状态值不能漂移：`#[repr(i32)]` 的判别值已在库里落地（只能在末尾追加）
    #[test]
    fn status_discriminants_are_stable() {
        assert_eq!(MessageStatus::Recalled.to_i32(), 0);
        assert_eq!(MessageStatus::Pending.to_i32(), 1);
        assert_eq!(MessageStatus::Processing.to_i32(), 2);
        assert_eq!(MessageStatus::Processed.to_i32(), 3);
        assert_eq!(MessageStatus::Failed.to_i32(), 4);
        // 5 是末尾追加的 Cancelled —— 0..=4 一个都不许动
        assert_eq!(MessageStatus::Cancelled.to_i32(), 5);
    }

    /// 判别值通道必须闭环：`from_i32(to_i32(x)) == x`，且 5 必须回到 Cancelled
    /// （落回 `Default` 会把「已取消」静默变成「待处理」—— 正好是最不能出的那种错）
    #[test]
    fn discriminant_roundtrip_covers_cancelled() {
        for s in [
            MessageStatus::Recalled,
            MessageStatus::Pending,
            MessageStatus::Processing,
            MessageStatus::Processed,
            MessageStatus::Failed,
            MessageStatus::Cancelled,
        ] {
            assert_eq!(
                MessageStatus::from_i32(s.to_i32()),
                s,
                "判别值往返漂移：{s:?} -> {}",
                s.to_i32()
            );
        }
        assert_eq!(MessageStatus::from(5i32), MessageStatus::Cancelled);
        assert_eq!(MessageStatus::from(5i64), MessageStatus::Cancelled);
        // 未知值仍落 Default（Pending），不 panic —— 既有约定不变
        assert_eq!(MessageStatus::from(99i32), MessageStatus::Pending);
    }

    /// serde 通道：无 rename，变体名原样（`"Cancelled"`）—— 锁死，不要写成小写
    #[test]
    fn cancelled_serializes_as_variant_name() {
        let json = serde_json::to_value(MessageStatus::Cancelled).expect("serialize");
        assert_eq!(json, serde_json::json!("Cancelled"));
        let back: MessageStatus = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, MessageStatus::Cancelled);
    }
}
