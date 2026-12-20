//! Attachment 模型
//!
//! Attachment 是通用上传文件资产，归属 Finance Domain 管理。

use std::path::{Component, Path, PathBuf};

use crate::models::transcript::{merge_transcript, split_description, transcript_from_description};
use common::enums::FileType;
use common::error::{Result, bail_err, err};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// 在附件根目录 [`attachments_dir`] 下把相对路径解析为绝对路径。
///
/// ## 这里是附件路径推导的唯一真相
///
/// DAO 的读写/存在性判断，以及所有第三方持有的实体，都必须从这里取路径。
/// 分头拼串一旦不一致，症状同样是「写到 A、读到 B」的静默串档。
///
/// ## 为什么这里是 `attachments_dir` 而不是全局 base
///
/// 附件根目录是**可注入的**（`dao::attachment::new_with_attachments_dir`），
/// 测试用它隔离临时目录。因此本函数必须收 ROOT 作为参数，由调用方给出「实际
/// 生效的存储根」——**禁止**在这里读全局配置，否则注入场景会算到真实目录。
///
/// ## 安全
///
/// `relative_path` 来自 DB / 外部输入：绝对路径、含 `..` 或任何非 Normal 组件
/// 一律拒绝（这里不依赖 `Path::starts_with`——它不规范化 `..`，拦不住穿越）。
pub fn attachment_file_abs_path(attachments_dir: &Path, relative_path: &str) -> Result<PathBuf> {
    if relative_path.trim().is_empty() {
        bail_err!(InvalidRequest, "附件相对路径不能为空");
    }
    let path = Path::new(relative_path);
    if path.is_absolute() {
        bail_err!(InvalidRequest, "附件路径不能是绝对路径");
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            _ => bail_err!(InvalidRequest, "附件路径包含非法路径片段"),
        }
    }
    Ok(attachments_dir.join(path))
}

/// 附件摘要来源：语音转写（平台自带转写 / `listen_audio` 耳朵工具按需听写写入
/// `description`，与图片摘要共用同字段）
pub const DESCRIPTION_SOURCE_ASR: &str = "asr";

/// 附件摘要来源：语音合成（`speak_text` 嘴巴工具生成的音频附件，`description`
/// 记录朗读文本）
pub const DESCRIPTION_SOURCE_TTS: &str = "tts";

/// AttachmentPo 持久化对象。
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct AttachmentPo {
    /// 上传文件资产 ID。
    pub id: String,
    /// 用户上传时的原始文件名，仅作 metadata 展示。
    pub original_name: String,
    /// 系统生成的存储文件名。
    pub stored_name: String,
    /// 相对 attachments 根目录的路径。
    pub relative_path: String,
    /// MIME 类型。
    pub mime_type: String,
    /// 文件类型。
    pub file_type: FileType,
    /// 文件大小（bytes）。
    pub size: i64,
    /// 用途标记。
    pub purpose: String,
    /// 附件内容摘要（Agent 识别后写入，描述「看到了什么」）。
    pub description: String,
    /// 附件用途摘要（结合用户文字推断的用途）。
    pub description_usage: String,
    /// 摘要来源（如 agent_tool）。
    pub description_source: String,
    /// 产出摘要的模型标识。
    pub description_model: String,
    /// 产出摘要时的消息 ID。
    pub description_message_id: String,
    /// 摘要写入时间戳（毫秒）；0 表示未写入。
    pub described_at: i64,
    /// 状态：0=已删除，1=正常。
    pub status: i32,
    /// 文件资产所属用户。
    pub root_user_id: String,
    /// 上传人。
    pub created_by: String,
    /// 最后修改人。
    pub modified_by: String,
    /// 创建时间戳（毫秒）。
    pub created_at: i64,
    /// 更新时间戳（毫秒）。
    pub updated_at: i64,
    /// 已解析的磁盘绝对路径（**不落库**；`None` = 该实例未经 DAO 解析）。
    ///
    /// DAO 读取（单条 / 列表）时用自己的 `attachments_dir`（可注入，测试隔离依赖它）
    /// 解析后回填，因此上层拿到实体就能直接定位文件，**不必再读全局配置拼路径**——
    /// 那样在注入场景会算到真实目录。字段不参与序列化，避免把服务器绝对路径漏给前端。
    ///
    /// `#[sqlx(skip)]`：本列不存在于 `attachments` 表，派生 `FromRow` 时直接取
    /// `Default::default()`（`PathBuf` 本身不是 SQL 可解码类型，用 `default` 不够）。
    #[sqlx(skip)]
    #[serde(skip)]
    pub abs_path: Option<PathBuf>,
}

/// Attachment 业务实体。
#[derive(Debug, Clone)]
pub struct Attachment {
    /// 底层持久化对象。
    pub po: AttachmentPo,
    /// 按需装配的文件读取结果。
    pub read_results: Vec<AttachmentReadResult>,
    /// 搜索命中信息（混合搜索时填充；普通查询为 None）。
    pub search_match: Option<crate::models::vector::SearchMatchInfo>,
}

/// Attachment 获取选项。
#[derive(Debug, Clone, Default)]
pub struct AttachmentGetOptions {
    /// 是否读取并返回文件内容。
    pub include_file_content: bool,
}

/// Attachment 文件读取结果。
#[derive(Debug, Clone)]
pub struct AttachmentReadResult {
    /// 相对 attachments 根目录的路径。
    pub relative_path: String,
    /// 文件 bytes。
    pub bytes: Vec<u8>,
    /// 文件大小（bytes）。
    pub size: usize,
}

/// 上传文件数据。
#[derive(Debug, Clone)]
pub struct AttachmentUpload {
    /// 原始文件名。
    pub original_name: String,
    /// MIME 类型。
    pub mime_type: String,
    /// 用途标记。
    pub purpose: String,
    /// 文件 bytes。
    pub bytes: Vec<u8>,
}

/// JSON 创建小型文本 Attachment 命令。
#[derive(Debug, Clone)]
pub struct TextAttachmentCreate {
    /// 安全文件名。
    pub file_name: String,
    /// UTF-8 文本内容。
    pub content: String,
    /// 可选 MIME 类型。
    pub mime_type: Option<String>,
    /// 可选用途。
    pub purpose: Option<String>,
}

/// 文本内容全量替换命令。
#[derive(Debug, Clone)]
pub struct TextContentUpdate {
    /// 新的 UTF-8 文本内容。
    pub content: String,
    /// 可选乐观锁时间戳。
    pub expected_updated_at: Option<i64>,
}

/// 附件摘要写入命令。
#[derive(Debug, Clone)]
pub struct AttachmentDescriptionUpdate {
    /// 内容摘要（看到了什么）。
    pub description: String,
    /// 用途摘要（结合用户文字推断的用途）。
    pub usage: String,
    /// 摘要来源（如 agent_tool）。
    pub source: String,
    /// 产出摘要的模型标识。
    pub model: String,
    /// 产出摘要时的消息 ID。
    pub message_id: String,
    /// 摘要写入时间戳（毫秒）。
    pub described_at: i64,
}

impl AttachmentDescriptionUpdate {
    /// 语音转写 → 附件摘要写入载荷（平台自带转写 / `listen_audio` 耳朵工具共用）
    ///
    /// 音频附件 `description` 与图片摘要共用同字段（来源标记为 ASR 转写）；`usage`
    /// 留给 Agent 后续按上下文补全，不在这里臆造用途。正文空白先 trim。
    pub fn from_voice_transcript(transcript: &str) -> Self {
        Self {
            description: transcript.trim().to_string(),
            usage: String::new(),
            source: DESCRIPTION_SOURCE_ASR.to_string(),
            model: String::new(),
            message_id: String::new(),
            described_at: common::constants::utils::current_timestamp_ms(),
        }
    }

    /// 语音转写 → 附件摘要写入载荷（合并式，耳朵工具回写专用）
    ///
    /// `description` 划成「人工说明 + `[语音转写]` 段」两块：已有人工说明保留，
    /// 只替换转写段；`force=true` 重听不会冲掉先前 `save_attachment_description`
    /// 写下的内容。兼容历史数据——`existing_source='asr'` 且无标记时整段是旧转写，
    /// 视为可替换段而非人工说明。
    ///
    /// `usage` / `model` / `message_id` 留给调用方按需要继承旧值，本方法只负责
    /// `description` 划区。
    pub fn from_voice_transcript_merged(
        existing: &str,
        existing_source: &str,
        transcript: &str,
    ) -> Self {
        let human = match split_description(existing) {
            (human, Some(_)) => human,
            (human, None) if existing_source != DESCRIPTION_SOURCE_ASR => human,
            _ => "",
        };
        let mut update = Self::from_voice_transcript(transcript);
        if let Some(merged) = merge_transcript(human, transcript) {
            update.description = merged;
        } else if !existing.trim().is_empty() {
            // 转写未变：保留原 description（含已有转写段与人工说明），不掉段。
            update.description = existing.trim().to_string();
        }
        update
    }

    /// 语音合成 → 附件摘要写入载荷（`speak_text` 嘴巴工具生成音频附件时写入朗读文本）
    ///
    /// 与图片摘要 / 语音转写共用 `description` 字段；来源标记为 `tts`。
    pub fn from_speech_text(text: &str) -> Self {
        Self {
            description: text.trim().to_string(),
            usage: String::new(),
            source: DESCRIPTION_SOURCE_TTS.to_string(),
            model: String::new(),
            message_id: String::new(),
            described_at: common::constants::utils::current_timestamp_ms(),
        }
    }
}

impl AttachmentPo {
    /// 附件里的语音转写全文（供耳朵缓存复用与唤醒资源行注入共用）。
    ///
    /// 新格式：`description` 含 `[语音转写]` 段，只取该段——人工说明不属于转写，
    /// 不能当转写返回给模型。历史格式：`description_source='asr'` 且无标记时
    /// 整段就是转写，原样返回，避免老数据突然失去缓存能力。
    pub fn voice_transcript(&self) -> Option<&str> {
        if let Some(text) = transcript_from_description(&self.description) {
            return Some(text);
        }
        if self.description_source == DESCRIPTION_SOURCE_ASR {
            let text = self.description.trim();
            return (!text.is_empty()).then_some(text);
        }
        None
    }
}

/// Attachment 文本内容业务返回对象。
#[derive(Debug, Clone)]
pub struct AttachmentTextContent {
    /// Attachment metadata。
    pub attachment: Attachment,
    /// UTF-8 文本内容。
    pub content: String,
    /// 编码名，当前固定为 utf-8。
    pub encoding: String,
    /// 内容大小（bytes）。
    pub size: u64,
    /// 更新时间戳（毫秒）。
    pub updated_at: i64,
}

impl Attachment {
    /// 从 PO 创建实体。
    pub fn from_po(po: AttachmentPo) -> Self {
        Self {
            po,
            read_results: Vec::new(),
            search_match: None,
        }
    }

    /// 添加文件读取结果。
    pub fn with_read_result(mut self, read_result: AttachmentReadResult) -> Self {
        self.read_results.push(read_result);
        self
    }

    /// 获取 ID。
    pub fn id(&self) -> &str {
        &self.po.id
    }

    /// 获取资产所属用户。
    pub fn root_user_id(&self) -> &str {
        &self.po.root_user_id
    }

    /// 附件实体文件在磁盘上的绝对路径。
    ///
    /// 取的是 DAO 读取实体时**已经解析好**的路径（用实际生效、可注入的附件根目录），
    /// 调用方无需也不应再自行读全局配置拼路径。手工 `AttachmentPo::new` 构造、
    /// 未经 DAO 读取的实例没有该值，此处返回 `Err`——那种场景请显式调用
    /// [`attachment_file_abs_path`] 并给出根目录。
    pub fn file_abs_path(&self) -> Result<PathBuf> {
        self.po.resolved_abs_path()
    }
}

impl AttachmentPo {
    /// 创建新的 AttachmentPo。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        original_name: String,
        stored_name: String,
        relative_path: String,
        mime_type: String,
        file_type: FileType,
        size: i64,
        purpose: String,
        root_user_id: String,
        created_by: String,
    ) -> Self {
        let now = common::constants::utils::current_timestamp_ms();
        Self {
            id,
            original_name,
            stored_name,
            relative_path,
            mime_type,
            file_type,
            size,
            purpose,
            description: String::new(),
            description_usage: String::new(),
            description_source: String::new(),
            description_model: String::new(),
            description_message_id: String::new(),
            described_at: 0,
            status: 1,
            root_user_id,
            created_by: created_by.clone(),
            modified_by: created_by,
            created_at: now,
            updated_at: now,
            abs_path: None,
        }
    }

    /// 生效 MIME 类型：泛型 `application/octet-stream` / 空值时按原始文件名后缀补齐。
    ///
    /// 写库归一（`AttachmentDal::create_from_upload`）上线前落库的附件可能存着泛型
    /// 类型。附件的所有读侧（详情 DTO、`/file` 响应头、唤醒视觉输入、派生资源）统一
    /// 走本方法，旧附件不必重传即可自愈：图片重新内联出图、能进视觉输入。
    pub fn effective_mime_type(&self) -> String {
        common::mime::normalize_or_infer(&self.mime_type, &self.original_name)
    }

    /// 标记为删除。
    pub fn mark_deleted(&mut self, modified_by: String) {
        self.status = 0;
        self.modified_by = modified_by;
        self.updated_at = common::constants::utils::current_timestamp_ms();
    }

    /// 由相对路径**推导**磁盘绝对路径（纯计算，不依赖 [`Self::abs_path`]）。
    ///
    /// 详见 [`attachment_file_abs_path`]：`attachments_dir` 必须由调用方给出实际
    /// 生效的存储根（可注入），不要在本层取全局配置。
    pub fn file_abs_path(&self, attachments_dir: &Path) -> Result<PathBuf> {
        attachment_file_abs_path(attachments_dir, &self.relative_path)
    }

    /// 取 DAO 读取时**已解析**的磁盘绝对路径。
    ///
    /// 优于 [`Self::file_abs_path`]：解析用的是 DAO 实例注入的根目录，测试隔离下
    /// 也能指向正确的临时目录。未经 DAO 读取的实例（手工构造）没有该值 → `Err`，
    /// 此时只能回退到显式传根目录的推导入口。
    pub fn resolved_abs_path(&self) -> Result<PathBuf> {
        self.abs_path.clone().ok_or_else(|| {
            err!(
                IoError,
                "附件 {} 的磁盘路径未解析（实例未经 DAO 读取）",
                self.id
            )
        })
    }
}

/// 附件的向量化：把「文件名 + AI 摘要 + 用途 + purpose」作为语义文本，
/// 与 `attachments_fts` 全文索引的四列口径一致——两个召回路查的是同一份语义。
///
/// payload 复用 `VectorPayload` 现有列（**不新增字段**：它是 bincode 宽结构，
/// 加字段会让存量向量集合解码失败并静默降级为纯 FTS）：
/// - `agent_id` ← `root_user_id`：归属用户，向量召回时下推过滤，防越权；
/// - `entity_type` ← `file_type`：文件类型（Document/Image/…）过滤；
/// - `status` ← `status`：仅落库（数字字符串），不进向量谓词——软删过滤由回表
///   `AttachmentQuery` 的 `status != 0` 兜底，向量路查不到的 PO 不会出现在结果里。
impl crate::models::vector::Vectorizable for AttachmentPo {
    fn vectorize_text(&self) -> String {
        [
            self.original_name.as_str(),
            self.description.as_str(),
            self.description_usage.as_str(),
            self.purpose.as_str(),
        ]
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
    }

    fn vector_collection() -> &'static str {
        "attachments"
    }

    fn vector_id(&self) -> &str {
        &self.id
    }

    fn vector_payload(&self) -> crate::models::vector::VectorPayload {
        use crate::models::vector::VectorPayload;
        VectorPayload {
            agent_id: Some(self.root_user_id.clone()),
            entity_type: Some(format!("{:?}", self.file_type)),
            status: Some(self.status.to_string()),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn root() -> PathBuf {
        PathBuf::from("/srv/ai_orz/attachments")
    }

    fn po_with(mime_type: &str, original_name: &str) -> AttachmentPo {
        AttachmentPo::new(
            "att-1".to_string(),
            original_name.to_string(),
            "stored".to_string(),
            "user-1/stored".to_string(),
            mime_type.to_string(),
            FileType::Document,
            8,
            String::new(),
            "user-1".to_string(),
            "user-1".to_string(),
        )
    }

    /// 泛型 MIME 按文件名补齐：写库归一上线前落库的历史附件靠这里自愈，
    /// 否则图片既进不了前端内联白名单，也进不了唤醒的 `image/*` 视觉白名单。
    #[test]
    fn vectorize_text_aligns_with_fts_columns() {
        use crate::models::vector::Vectorizable;
        let mut po = po_with("text/plain", "install.md");
        assert_eq!(
            <AttachmentPo as Vectorizable>::vectorize_text(&po),
            "install.md",
            "无摘要时只有文件名"
        );
        po.description = "安装步骤手册".to_string();
        po.description_usage = "指导新人部署".to_string();
        po.purpose = "skill".to_string();
        let text = <AttachmentPo as Vectorizable>::vectorize_text(&po);
        assert!(text.contains("install.md"));
        assert!(text.contains("安装步骤手册"));
        assert!(text.contains("指导新人部署"));
        assert!(text.contains("skill"));
        assert_eq!(
            <AttachmentPo as Vectorizable>::vector_collection(),
            "attachments"
        );
        // payload 用 agent_id 承载归属，供向量召回下推过滤
        let payload = <AttachmentPo as Vectorizable>::vector_payload(&po);
        assert_eq!(payload.agent_id.as_deref(), Some("user-1"));
    }

    #[test]
    fn effective_mime_type_infers_from_original_name() {
        assert_eq!(
            po_with("application/octet-stream", "截图.png").effective_mime_type(),
            "image/png"
        );
        assert_eq!(po_with("", "clip.mp4").effective_mime_type(), "video/mp4");
        // 后缀也识别不出时保持泛型，不瞎猜
        assert_eq!(
            po_with("application/octet-stream", "blob").effective_mime_type(),
            common::mime::OCTET_STREAM
        );
    }

    /// 具体类型原样返回，不被后缀覆盖。
    #[test]
    fn effective_mime_type_keeps_specific_value() {
        assert_eq!(
            po_with("image/webp", "cat.png").effective_mime_type(),
            "image/webp"
        );
    }

    #[test]
    fn resolves_under_given_attachments_root() {
        let abs = attachment_file_abs_path(&root(), "user-1/report.md").unwrap();
        assert_eq!(abs, root().join("user-1/report.md"));
    }

    /// 解析只相对**传入的**根目录，不得偷偷读全局配置——DAO 的测试隔离依赖这条。
    #[test]
    fn honors_injected_root() {
        let injected = PathBuf::from("/tmp/unit-xyz");
        let abs = attachment_file_abs_path(&injected, "a.txt").unwrap();
        assert!(abs.starts_with(&injected));
        assert_ne!(
            abs,
            attachment_file_abs_path(&root(), "a.txt").unwrap(),
            "不同 root 必须给出不同结果"
        );
    }

    /// relative_path 来自 DB / 外部输入，逃逸写法必须被拒。
    #[test]
    fn rejects_traversal_and_absolute_paths() {
        for evil in ["../secret.txt", "/etc/passwd", "a/../../b.txt", ""] {
            assert!(
                attachment_file_abs_path(&root(), evil).is_err(),
                "应拒绝非法附件路径: {evil:?}"
            );
        }
    }

    #[test]
    fn po_delegates_to_shared_resolver() {
        let po = AttachmentPo::new(
            "att-1".to_string(),
            "a.txt".to_string(),
            "stored".to_string(),
            "user-1/a.txt".to_string(),
            "text/plain".to_string(),
            FileType::Document,
            8,
            String::new(),
            "user-1".to_string(),
            "user-1".to_string(),
        );
        assert_eq!(
            po.file_abs_path(&root()).unwrap(),
            attachment_file_abs_path(&root(), "user-1/a.txt").unwrap()
        );
    }

    /// DAO 回填的路径优先：实体直接取用，不再需要调用方给根目录。
    #[test]
    fn entity_prefers_dao_resolved_abs_path() {
        let mut po = AttachmentPo::new(
            "att-1".to_string(),
            "a.txt".to_string(),
            "stored".to_string(),
            "user-1/a.txt".to_string(),
            "text/plain".to_string(),
            FileType::Document,
            8,
            String::new(),
            "user-1".to_string(),
            "user-1".to_string(),
        );
        // 未经 DAO 读取 → 没有解析结果，必须报错而不是悄悄算到别的目录
        assert!(po.resolved_abs_path().is_err());

        let injected = PathBuf::from("/tmp/injected-root");
        po.abs_path = Some(injected.join("user-1/a.txt"));
        assert_eq!(
            po.resolved_abs_path().unwrap(),
            injected.join("user-1/a.txt")
        );
        assert_eq!(
            Attachment::from_po(po).file_abs_path().unwrap(),
            injected.join("user-1/a.txt")
        );
    }

    /// 绝对路径属于服务器内部信息，序列化（如审计/日志场景）不得外泄。
    #[test]
    fn abs_path_is_not_serialized() {
        let mut po = AttachmentPo::new(
            "att-1".to_string(),
            "a.txt".to_string(),
            "stored".to_string(),
            "user-1/a.txt".to_string(),
            "text/plain".to_string(),
            FileType::Document,
            8,
            String::new(),
            "user-1".to_string(),
            "user-1".to_string(),
        );
        po.abs_path = Some(root().join("user-1/a.txt"));
        let json = serde_json::to_string(&po).unwrap();
        assert!(!json.contains("abs_path"), "实际: {json}");
        assert!(!json.contains("/srv/ai_orz"), "实际: {json}");
    }

    /// 嘴巴合成音频的摘要载荷：朗读文本写 description，来源标 `tts`，空白先 trim。
    #[test]
    fn speech_text_description_update_marks_tts_source_and_trims() {
        let update = AttachmentDescriptionUpdate::from_speech_text("  早上好  ");
        assert_eq!(update.description, "早上好");
        assert_eq!(update.source, DESCRIPTION_SOURCE_TTS);
        assert!(update.usage.is_empty(), "用途留给 Agent 后续按上下文补全");
        assert!(update.described_at > 0, "写入时间戳必须落正数");
    }
}
