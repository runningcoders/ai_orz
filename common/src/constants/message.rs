//! 消息相关常量
//!
//! 目前只有一件事：给「默认会话」一个可寻址的虚拟 project id。
//!
//! 该哨兵是「默认对话 = 默认虚拟项目」这一概念的**查询期别名**，消息与任务两个域
//! 共用同一个取值：消息侧对应 `messages.project_id IS NULL` 的默认会话；任务侧对应
//! `tasks.project_id IS NULL` 的**游离任务**（尚未挂载任何项目的零散任务）。
//! 产物当前硬绑定真实项目（`ArtifactDetail.project_id` 必填），故暂不参与。

/// 默认会话（虚拟群组）的哨兵 project id
///
/// ## 为什么需要它
///
/// 消息表里「默认会话」（不挂在任何项目下的对话）是用 `project_id = NULL` 表达的。
/// 但 `MessageQuery::project_id` / `ListMessagesRequest::project_id` 的 `None` 已经被
/// 占用为「**不限制该条件**」，语义上是「返回全部消息」。一个字段两义，读侧就永远
/// 无法精确表达「我只要默认会话」——只能退化成「拉全组织消息、前端再过滤」，
/// 于是出现两个后果：
///
/// 1. 分页失真：一页原始消息可能被滤到一条不剩，`total` / `has_more` 都不再可信；
/// 2. 翻不到头：前端连翻 N 页仍被滤空后，游标停在原地，用户再怎么上拉也拿不到
///    更早的默认会话消息（列表没变化 → 不再产生滚动事件 → 死局）。
///
/// 哨兵值把「默认会话」从 `None` 里拆出来，让它在读侧成为一个真正可寻址的取值：
///
/// | 传入值                    | 语义                                  |
/// |---------------------------|---------------------------------------|
/// | `None`                    | 不过滤，返回全部                        |
/// | `Some(DEFAULT_CONVERSATION_PROJECT_ID)` | 只要 `project_id IS NULL` 的默认会话 |
/// | `Some(真实 project id)`   | 该项目的会话                            |
///
/// ⚠️ 消息侧读路径对默认会话**还会按归属用户收窄**：`list_messages` 检测到本哨兵时
/// 强制注入 `root_user_id = ctx.uid()`，于是「默认对话」= 与我相关的无项目消息
/// （我发的 / 发给我的 / Agent 间但归属我的），而不是全组织无项目消息的大杂烩。
/// 这条约束只作用于消息列表；任务侧的游离任务与 Agent 私聊（传 `None`）不受影响。
///
/// ## 关键约束：只存在于查询侧，永不落库
///
/// 它是**查询期别名**，不是真的数据。写路径（`send_message*`）必须先经
/// [`normalize_project_id`] 折叠回 `None`，落到库里仍然是 `NULL`：
///
/// - 库里若真存了 `'__default__'`，所有 `project_id.is_none()` 的既有判定
///   （收件人路由、项目查询、prompt 组装）都会失效；
/// - 反之，只要读侧翻译、写侧折叠，就**零迁移零回填**，历史数据一行都不用动。
///
/// ## 为什么不会和真实 id 撞车
///
/// 真实 project id 是 UUIDv7 simple（只含 `[0-9a-f]`）。本常量含下划线，构造上不可能相等，
/// 因此无需任何校验即可保证唯一性。
pub const DEFAULT_CONVERSATION_PROJECT_ID: &str = "__default__";

/// 判断给定 project id 是否是「默认会话」哨兵值
///
/// `None`（= 不过滤）不是默认会话，返回 `false`。
pub fn is_default_conversation(project_id: Option<&str>) -> bool {
    matches!(project_id, Some(id) if id == DEFAULT_CONVERSATION_PROJECT_ID)
}

/// 写路径归一化：哨兵值折叠为 `None`（落库为 `NULL`），其余原样返回
///
/// 见 [`DEFAULT_CONVERSATION_PROJECT_ID`] 的「只存在于查询侧」一节：任何要把
/// `project_id` 写进库、或拿它去查真实项目的路径，都必须先过这里。
pub fn normalize_project_id(project_id: Option<&str>) -> Option<&str> {
    match project_id {
        Some(id) if id == DEFAULT_CONVERSATION_PROJECT_ID => None,
        other => other,
    }
}

/// 渠道适配层的「纯图片占位」正文
///
/// 飞书 / 微信入站把**没有文字**的纯图片消息落成这个占位（见
/// `service::dal::lark` / `service::dal::wechat` 的适配实现）。入站在适配层把
/// 附件解析成 `[文件名](attachment:id)` 引用时，占位必须被引用**整体替代**，
/// 否则正文会变成「[图片] + 引用」的重复占位。
///
/// 生产方是适配层、消费方是入站 producer（`compose_inbound_content`），跨层共用
/// 才放 common：任一侧改字面量都会让「纯图片消息多一行 `[图片]`」悄无声息地
/// 回归，两边必须认同一个常量。⚠️ 只在确实有附件时替换：用户手打这三个字且
/// 不带附件时必须原样保留。
pub const IMAGE_ONLY_PLACEHOLDER: &str = "[图片]";

/// 飞书 / 微信入站把没有文字说明的纯语音消息落成的占位（与图片占位同口径）
///
/// 生产方是适配层、消费方是入站 producer；转写文字写入后由 producer 替换成
/// 「[语音转写] ...」正文，不保留占位。
pub const AUDIO_ONLY_PLACEHOLDER: &str = "[语音]";

/// 音频附件/产物 `description` 里语音转写段的起始标记（前后端共用）
///
/// description 划区为「人工说明 + `[语音转写]` 段」：只有段内可被 `force=true`
/// 重听替换，人工说明保留。后端 `models::transcript` 与前端语音气泡都认这一常量，
/// 任一侧改字面量都会让气泡显示错内容、或模型把人工说明当转写读走。
pub const VOICE_TRANSCRIPT_MARKER: &str = "[语音转写]";

/// 系统发送者的保留 ID。
///
/// `users` / `agents` 两张表里都不存在这个 ID（用户与 Agent 的 ID 都是 UUIDv7），
/// 因此它可以安全地作为「无实体发送者」的哨兵：系统通知、框架派发、日程提醒
/// 等场景用它表达「发送者是系统，不是某个 Agent，也不是某个用户」。
///
/// ⚠️ 写消息时必须与 `MessageRole::System` 配套使用。历史上 `send_to_user`
/// 把发送者角色硬编码成 `Agent`，导致 `from_role=Agent, from_id=system` 的错位
/// 记录——角色必须由发送者 ID 推导，不能由调用入口写死。
pub const SYSTEM_SENDER_ID: &str = "system";

/// 判断发送者 ID 是否是系统哨兵
pub fn is_system_sender(id: &str) -> bool {
    id == SYSTEM_SENDER_ID
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_conversation_detection() {
        assert!(is_default_conversation(Some(
            DEFAULT_CONVERSATION_PROJECT_ID
        )));
        // None = 不过滤，不是默认会话
        assert!(!is_default_conversation(None));
        // 真实 UUIDv7 不是默认会话
        assert!(!is_default_conversation(Some(
            "0192f3a1-7c4e-7000-8a2b-0d1e2f3a4b5c"
        )));
    }

    #[test]
    fn sentinel_can_never_collide_with_uuid() {
        // UUID 字符集不含下划线 → 构造上不可能相等
        assert!(
            DEFAULT_CONVERSATION_PROJECT_ID
                .chars()
                .any(|c| !c.is_ascii_hexdigit() && c != '-')
        );
    }

    #[test]
    fn normalize_folds_sentinel_to_none() {
        assert_eq!(
            normalize_project_id(Some(DEFAULT_CONVERSATION_PROJECT_ID)),
            None
        );
        assert_eq!(normalize_project_id(None), None);
        assert_eq!(
            normalize_project_id(Some("0192f3a1-7c4e-7000-8a2b-0d1e2f3a4b5c")),
            Some("0192f3a1-7c4e-7000-8a2b-0d1e2f3a4b5c")
        );
    }
}
