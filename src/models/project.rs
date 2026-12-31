//! Project 模块
//!
//! 包含：
//! - ProjectPo - 持久化对象（只在 DAO/DAL 层使用）
//! - Project - 业务实体（Domain 层使用，包含聚合关系和业务方法）

use crate::pkg::request_context::{EnrichContext, RequestContextBuilder};
use common::api::ArtifactDetail;
use common::constants::utils;
use common::enums::project::{ProjectKind, ProjectStatus};
use common::models::{ModelCallStats, ProjectProgressSummary, ProjectStats};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// ProjectPo 项目持久化对象
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ProjectPo {
    /// 项目 ID
    pub id: String,
    /// 项目名称
    pub name: String,
    /// 项目详细描述
    pub description: String,
    /// 项目运作流程描述，各角色协作方式（可选，为空使用默认流程）
    pub workflow: Option<String>,
    /// 用户对项目的指导建议，Agent 执行时参考（可选）
    pub guidance: Option<String>,
    /// 项目状态
    pub status: ProjectStatus,
    /// 项目类型（普通项目 / Reflex 工作区等；创建时确定，后续不可经更新接口变更）
    pub kind: ProjectKind,
    /// 优先级（数值越大优先级越高）
    pub priority: i32,
    /// 标签列表（JSON 数组字符串）
    pub tags: String,
    /// 根用户 ID：这个项目最终归属哪个用户
    pub root_user_id: String,
    /// 负责人 Agent ID（PMO 推进项目），可为空
    pub owner_agent_id: Option<String>,
    /// 开始时间戳（毫秒），可为空
    pub start_at: Option<i64>,
    /// 截止时间戳（毫秒），可为空
    pub due_at: Option<i64>,
    /// 结束时间戳（毫秒），可为空
    pub end_at: Option<i64>,
    /// 创建者用户 ID（可能是 Agent 创建）
    pub created_by: String,
    /// 最后修改者用户 ID
    pub modified_by: String,
    /// 创建时间戳（毫秒）
    pub created_at: i64,
    /// 更新时间戳（毫秒）
    pub updated_at: i64,
    /// 执行计划（Agent Loop 规划阶段产出）
    pub execution_plan: Option<String>,
    /// 执行结果（Agent Loop 执行阶段产出）
    pub execution_result: Option<String>,
    /// 上次项目跟进时间（定时巡检触发时更新）
    pub last_followup_at: Option<i64>,
}

/// Project 业务实体
///
/// 聚合所有相关信息：项目基本信息 + 任务列表
/// 这是 Domain 层返回给上层的类型
#[derive(Debug, Clone)]
pub struct Project {
    /// 底层持久化对象
    pub po: ProjectPo,
    /// 搜索匹配元信息（搜索场景下由 DAL 层填充）
    pub search_match: Option<crate::models::vector::SearchMatchInfo>,
    /// 统计数据（由 DAL 层按需注入）
    pub stats: Option<ProjectStats>,
    /// 模型调用统计数据（由 DAL 层按需注入）
    pub model_call_stats: Option<ModelCallStats>,
    /// 任务依赖图（Mermaid 字符串，由 Domain 层按需注入）
    pub task_graph: Option<String>,
    /// 产物列表（由 Domain 层按需注入）
    pub artifacts: Option<Vec<ArtifactDetail>>,
    /// 项目进度汇总（实时计算，不持久化）
    pub progress_summary: Option<ProjectProgressSummary>,
}

impl Project {
    /// 从 PO 创建 Project
    pub fn from_po(po: ProjectPo) -> Self {
        Self {
            po,
            search_match: None,
            stats: None,
            model_call_stats: None,
            task_graph: None,
            artifacts: None,
            progress_summary: None,
        }
    }

    /// 创建新的 Project
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        name: String,
        description: String,
        workflow: Option<String>,
        guidance: Option<String>,
        priority: i32,
        tags: Vec<String>,
        root_user_id: String,
        owner_agent_id: Option<String>,
        start_at: Option<i64>,
        due_at: Option<i64>,
        end_at: Option<i64>,
        created_by: String,
    ) -> Self {
        Self {
            po: ProjectPo::new(
                id,
                name,
                description,
                workflow,
                guidance,
                priority,
                tags,
                root_user_id,
                owner_agent_id,
                start_at,
                due_at,
                end_at,
                created_by,
            ),
            search_match: None,
            stats: None,
            model_call_stats: None,
            task_graph: None,
            artifacts: None,
            progress_summary: None,
        }
    }

    /// 转换为 PO（消耗 self）
    pub fn into_po(self) -> ProjectPo {
        self.po
    }

    /// 获取项目 ID
    pub fn id(&self) -> &str {
        &self.po.id
    }

    /// 获取项目名称
    pub fn name(&self) -> &str {
        &self.po.name
    }

    /// 获取项目状态
    pub fn status(&self) -> ProjectStatus {
        self.po.status
    }

    /// 获取项目优先级
    pub fn priority(&self) -> i32 {
        self.po.priority
    }

    /// 判断项目是否已完成
    pub fn is_completed(&self) -> bool {
        matches!(self.po.status, ProjectStatus::Completed)
    }

    /// 判断项目是否已归档
    pub fn is_archived(&self) -> bool {
        matches!(self.po.status, ProjectStatus::Archived)
    }

    /// 完成项目
    pub fn complete(&mut self) {
        self.po.status = ProjectStatus::Completed;
        self.po.end_at = Some(utils::current_timestamp_ms());
    }

    /// 生成 Prompt 用的摘要字符串
    ///
    /// 用于在 Prompt 中注入项目上下文，让 Agent 感知当前消息所属的业务场景。
    /// 仅包含关键字段，避免冗长。
    pub fn to_prompt_summary(&self) -> String {
        let mut s = String::from("【项目上下文】\n");
        s.push_str(&format!("- 项目ID: {}\n", self.po.id));
        s.push_str(&format!("- 项目名称: {}\n", self.po.name));
        if !self.po.description.is_empty() {
            s.push_str(&format!("- 项目描述: {}\n", self.po.description));
        }
        s.push_str(&format!("- 项目状态: {:?}\n", self.po.status));
        if let Some(owner_agent_id) = &self.po.owner_agent_id {
            s.push_str(&format!("- 负责Agent: {}\n", owner_agent_id));
        }
        // 归属用户是 Agent 主动上报（send_message）时的目标对象，必须给出 id，
        // 否则后台唤醒场景下 Agent 无从填写 to_user_id（详见 consumer::message 的兜底投递）。
        if !self.po.root_user_id.is_empty() {
            s.push_str(&format!(
                "- 项目归属用户: {}（send_message 的 to_user_id）\n",
                self.po.root_user_id
            ));
        }
        // 时间字段用绝对时间渲染（YYYY-MM-DD HH:MM）：相对时长（"5 小时"）随当前时刻
        // 漂移，分钟级变化会让本区块字节级变化，作废 Prompt 前缀缓存中其后的一切
        // （含【历史对话】）；绝对时间仅在数据本身变更时变化，时长语义由模型自行推算
        if let Some(start_at) = self.po.start_at {
            s.push_str(&format!("- 启动时间: {}\n", format_datetime(start_at)));
        }
        if let Some(last_followup_at) = self.po.last_followup_at {
            s.push_str(&format!(
                "- 上次跟进时间: {}\n",
                format_datetime(last_followup_at)
            ));
        }
        if let Some(workflow) = &self.po.workflow
            && !workflow.trim().is_empty()
        {
            s.push_str(&format!("- 运作流程: {}\n", workflow));
        }
        if let Some(guidance) = &self.po.guidance
            && !guidance.trim().is_empty()
        {
            s.push_str(&format!("- 指导建议: {}\n", guidance));
        }
        s.push_str("- 请审视：项目状态与进度是否与实际进展一致？必要时通过 update_project_status 流转状态、update_project 更新执行计划与跟进时间。\n");
        s
    }
}

/// 毫秒时间戳 → 本地时间的可读日期时间（如 "2026-09-15 10:30"）
///
/// 不用相对时长（"3 天前"）：它会随当前时刻漂移（分钟级变化），注入 Prompt 后
/// 导致【项目上下文】区块字节级变化，作废前缀缓存中其后的一切；
/// 绝对时间仅在数据本身变更时变化，对 Prompt 前缀缓存友好。
pub(crate) fn format_datetime(from_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(from_ms)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "未知".to_string())
}

impl ProjectPo {
    /// 创建新的 ProjectPo
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        name: String,
        description: String,
        workflow: Option<String>,
        guidance: Option<String>,
        priority: i32,
        tags: Vec<String>,
        root_user_id: String,
        owner_agent_id: Option<String>,
        start_at: Option<i64>,
        due_at: Option<i64>,
        end_at: Option<i64>,
        created_by: String,
    ) -> Self {
        let now = utils::current_timestamp_ms();
        // tags 序列化为 JSON 字符串存储
        let tags_json = serde_json::to_string(&tags).unwrap_or_default();
        Self {
            id,
            name,
            description,
            workflow,
            guidance,
            status: ProjectStatus::default(),
            kind: ProjectKind::default(),
            priority,
            tags: tags_json,
            root_user_id,
            owner_agent_id,
            start_at,
            due_at,
            end_at,
            created_by: created_by.clone(),
            modified_by: created_by,
            created_at: now,
            updated_at: now,
            execution_plan: None,
            execution_result: None,
            last_followup_at: None,
        }
    }

    /// 反序列化得到标签列表
    pub fn get_tags(&self) -> Vec<String> {
        serde_json::from_str(&self.tags).unwrap_or_default()
    }
}

impl crate::pkg::request_context::EnrichContext for ProjectPo {
    fn enrich(
        &self,
        builder: crate::pkg::request_context::RequestContextBuilder,
    ) -> crate::pkg::request_context::RequestContextBuilder {
        builder
            .project_id(self.id.clone())
            .try_agent_id(self.owner_agent_id.clone())
    }
}

impl EnrichContext for Project {
    fn enrich(&self, builder: RequestContextBuilder) -> RequestContextBuilder {
        self.po.enrich(builder)
    }
}

// ==================== Vectorizable 实现 ====================

impl crate::models::vector::Vectorizable for ProjectPo {
    fn vectorize_text(&self) -> String {
        // ProjectPo 向量化：name + description + workflow + guidance
        // workflow 和 guidance 可能为 NULL/空，跳过空值避免多余换行
        let mut parts: Vec<&str> = vec![&self.name, &self.description];
        if let Some(w) = &self.workflow
            && !w.trim().is_empty()
        {
            parts.push(w.as_str());
        }
        if let Some(g) = &self.guidance
            && !g.trim().is_empty()
        {
            parts.push(g.as_str());
        }
        parts.join("\n")
    }

    fn vector_collection() -> &'static str {
        "projects"
    }

    fn vector_id(&self) -> &str {
        &self.id
    }

    fn vector_payload(&self) -> crate::models::vector::VectorPayload {
        // entity_type 复用为项目 kind（与附件 file_type→entity_type 同一范式）：
        // VectorPayload 是 bincode 宽结构，不能新增字段（会让存量向量解码失败），
        // 且 entity_type 在 Lance/SqliteVss 平铺列已存在，无需改 schema。
        crate::models::vector::VectorPayload {
            agent_id: self.owner_agent_id.clone(),
            entity_type: Some(self.kind.as_str().to_string()),
            tags: Some(self.tags.clone()),
            ..Default::default()
        }
    }
}

impl crate::models::vector::Vectorizable for Project {
    fn vectorize_text(&self) -> String {
        self.po.vectorize_text()
    }

    fn vector_collection() -> &'static str {
        "projects"
    }

    fn vector_id(&self) -> &str {
        self.po.vector_id()
    }

    fn vector_payload(&self) -> crate::models::vector::VectorPayload {
        self.po.vector_payload()
    }
}

// ==================== ProjectProgressSummary ====================

// 注：ProjectProgressSummary 结构体定义在 common::models::stats 中，
// 以便 common::api::project::GetProjectResponse 可直接引用。
// 由于 orphan 规则限制，无法在 backend crate 中为 common 类型定义 inherent impl，
// 这里使用自由函数提供构造方法。

/// 根据任务列表实时计算项目进度汇总
pub fn progress_summary_from_tasks(tasks: &[crate::models::task::Task]) -> ProjectProgressSummary {
    let total = tasks.len();
    let mut completed = 0;
    let mut in_progress = 0;
    let mut pending = 0;
    let mut cancelled = 0;
    let mut archived = 0;
    let mut total_progress: u32 = 0;

    for task in tasks {
        total_progress += task.po.progress as u32;
        match task.po.status {
            common::enums::task::TaskStatus::Completed => completed += 1,
            common::enums::task::TaskStatus::InProgress => in_progress += 1,
            common::enums::task::TaskStatus::Pending => pending += 1,
            // 已提交但未验收 = 项目尚未完成，计入「进行中」，避免进度汇总虚高。
            common::enums::task::TaskStatus::PendingReview => in_progress += 1,
            common::enums::task::TaskStatus::Cancelled => cancelled += 1,
            common::enums::task::TaskStatus::Archived => archived += 1,
        }
    }

    ProjectProgressSummary {
        total_tasks: total,
        completed,
        in_progress,
        pending,
        blocked: 0,
        cancelled,
        archived,
        overall_percent: if total > 0 {
            total_progress / total as u32
        } else {
            0
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 时间字段渲染为固定格式的本地日期时间，不随调用时刻漂移（前缀缓存友好）
    #[test]
    fn format_datetime_renders_stable_local_datetime() {
        let s = format_datetime(1_757_905_800_000);
        let parsed = chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M")
            .expect("应渲染为 YYYY-MM-DD HH:MM 格式");
        assert_eq!(parsed.format("%Y-%m-%d %H:%M").to_string(), s);

        // 非法毫秒值优雅降级，不 panic
        assert_eq!(format_datetime(i64::MAX), "未知");
    }

    /// 测试用 Task 夹具：只关心 status 与 progress，其余字段取默认
    fn make_task(
        status: common::enums::task::TaskStatus,
        progress: i32,
    ) -> crate::models::task::Task {
        let mut po = crate::models::task::TaskPo::new(
            "t".to_string(),
            "任务".to_string(),
            String::new(),
            0,
            Vec::new(),
            None,
            None,
            None,
            Vec::new(),
            "u1".to_string(),
            common::enums::AssigneeType::User,
            "u1".to_string(),
            Some("p1".to_string()),
            "u1".to_string(),
        );
        po.status = status;
        po.progress = progress;
        crate::models::task::Task::from_po(po)
    }

    /// 归档任务计入 archived，total 仍 = tasks.len()、overall_percent 分母不排除归档
    #[test]
    fn progress_summary_counts_archived_without_touching_overall_percent() {
        use common::enums::task::TaskStatus;
        let tasks = vec![
            make_task(TaskStatus::Completed, 100),
            make_task(TaskStatus::Completed, 100),
            make_task(TaskStatus::Completed, 100),
            make_task(TaskStatus::Completed, 100),
            make_task(TaskStatus::Completed, 100),
            make_task(TaskStatus::Completed, 100),
            make_task(TaskStatus::Archived, 0),
            make_task(TaskStatus::Archived, 0),
        ];
        let s = progress_summary_from_tasks(&tasks);
        assert_eq!(
            s.total_tasks, 8,
            "total 仍 = tasks.len()，归档任务计入 total"
        );
        assert_eq!(s.completed, 6);
        assert_eq!(s.archived, 2, "归档任务应计入 archived");
        assert_eq!(s.cancelled, 0);
        assert_eq!(
            s.overall_percent, 75,
            "overall_percent 分母不排除 archived：600 / 8 = 75"
        );
    }

    /// 无归档任务时 archived = 0，其余计数口径与旧行为一致（含 PendingReview 归进行中）
    #[test]
    fn progress_summary_without_archived_keeps_behavior() {
        use common::enums::task::TaskStatus;
        let tasks = vec![
            make_task(TaskStatus::Pending, 0),
            make_task(TaskStatus::PendingReview, 100),
            make_task(TaskStatus::InProgress, 50),
            make_task(TaskStatus::Completed, 100),
            make_task(TaskStatus::Cancelled, 0),
        ];
        let s = progress_summary_from_tasks(&tasks);
        assert_eq!(s.total_tasks, 5);
        assert_eq!(s.archived, 0);
        assert_eq!(s.completed, 1);
        assert_eq!(s.in_progress, 2, "PendingReview 仍归进行中");
        assert_eq!(s.pending, 1);
        assert_eq!(s.cancelled, 1);
        assert_eq!(s.blocked, 0);
        assert_eq!(s.overall_percent, 50, "(0 + 100 + 50 + 100 + 0) / 5 = 50");
    }

    /// 旧 JSON（无 archived 键）反序列化得 archived = 0：契约向后兼容靠 #[serde(default)]
    #[test]
    fn progress_summary_deserializes_without_archived_field() {
        let json = r#"{
            "total_tasks": 3,
            "completed": 2,
            "in_progress": 0,
            "pending": 0,
            "blocked": 0,
            "cancelled": 1,
            "overall_percent": 66
        }"#;
        let s: ProjectProgressSummary =
            serde_json::from_str(json).expect("无 archived 键的旧 JSON 应可反序列化");
        assert_eq!(s.archived, 0);
        assert_eq!(s.total_tasks, 3);
        assert_eq!(s.cancelled, 1);
        assert_eq!(s.overall_percent, 66);
    }
}
