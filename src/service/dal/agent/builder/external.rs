//! ExternalPromptBuilder——外包 Agent 独立任务书构建器
//!
//! # 与内部 Builder 的分界
//!
//! 内部 `DefaultPromptBuilder` 组织的是「索引 + 引导 + Agent 自己调工具拿全文」；
//! 外包 Agent 没有我方工具、技能与数据库，因此本类型**不复用** `DefaultPromptBuilder`，
//! 而是把人设、项目、任务完整要求、消息、记忆、知识、附件路径一次性拼成完整任务书，
//! 并给出明确的目录契约：
//!
//! - 输入：任务书给出【输入索引】——确定路径的附件/产物直接给绝对路径，未给路径的
//!   到项目目录或 Agent 默认工作目录下按名称/ID 查找；框架只做索引、不复制文件；
//! - 产出：直接写入当前 task 目录，框架回扫后主动注册为任务产物。
//!
//! 不注入任何内部工具/技能引导，也不注入内部回复仲裁与协作压力话术。

use crate::models::agent::{Agent, ExternalAgentConfig};
use crate::models::message::Message;
use crate::models::project::{Project, format_datetime};
use crate::models::prompt_builder::PromptBuilder;
use crate::models::skill::SkillPo;
use crate::models::task::Task;
use crate::models::user::UserPo;
use std::path::PathBuf;

/// 模板占位符：System 部分（契约 + 人设 + 项目/任务/目录）
const PH_SYSTEM: &str = "{system}";
/// 模板占位符：User 部分（消息/记忆/知识/输入与交付自检）
const PH_USER: &str = "{user}";
/// 模板占位符：完整任务书
const PH_PROMPT: &str = "{prompt}";

/// 外包 Agent 任务书构建器（与内部 Prompt 体系完全独立）
#[derive(Debug, Clone, Default)]
pub struct ExternalPromptBuilder {
    agent_id: String,
    persona: Option<String>,
    user_profile: Option<String>,
    project: Option<Project>,
    task: Option<Task>,
    project_dir: Option<PathBuf>,
    agent_dir: Option<PathBuf>,
    agent_workspace_dir: Option<PathBuf>,
    task_dir: Option<PathBuf>,
    inputs_dir: Option<PathBuf>,
    input_refs: Vec<(String, Option<PathBuf>)>,
    prior_messages: Vec<String>,
    memory_recall: Vec<String>,
    knowledge: Vec<String>,
    resource_lines: Vec<String>,
    current_message: Option<String>,
    prompt_template: Option<String>,
    trace_id: Option<String>,
}

impl ExternalPromptBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置项目目录（输入资料与协作文件的根）
    pub fn project_dir(&mut self, dir: Option<PathBuf>) {
        self.project_dir = dir;
    }

    /// 设置 Agent 私有根目录
    pub fn agent_dir(&mut self, dir: Option<PathBuf>) {
        self.agent_dir = dir;
    }

    /// 设置 Agent 默认工作目录（未指定路径的产物在此或项目目录下查找）
    pub fn agent_workspace_dir(&mut self, dir: Option<PathBuf>) {
        self.agent_workspace_dir = dir;
    }

    /// 设置当前任务产出目录（唯一交付出口）
    pub fn task_dir(&mut self, dir: PathBuf) {
        self.task_dir = Some(dir);
    }

    /// 设置超长正文落盘目录（不存放引用产物副本）
    pub fn inputs_dir(&mut self, dir: PathBuf) {
        self.inputs_dir = Some(dir);
    }

    /// 设置输入索引（label + 确定路径；路径为 `None` 时引导外包自行查找）
    pub fn input_refs(&mut self, refs: Vec<(String, Option<PathBuf>)>) {
        self.input_refs = refs;
    }

    /// 追加一条「正文过长已落盘」的指针行（由派单侧落盘后注入）
    pub fn push_context_line(&mut self, section: ContextSection, line: String) {
        match section {
            ContextSection::PriorMessages => self.prior_messages.push(line),
            ContextSection::Memory => self.memory_recall.push(line),
            ContextSection::Knowledge => self.knowledge.push(line),
            ContextSection::Resource => self.resource_lines.push(line),
        }
    }

    fn render_contract(&self) -> String {
        let mut s = String::from(
            "【外包协作契约】\n\
             你以独立承接方身份执行本任务，运行环境与我方内部 Agent 不同：\n\
             - 你无法访问我方内部工具、技能与数据库；本任务书已一次性给出完整上下文与输入索引。\n\
             - 需要项目材料时，直接按【目录与路径约定】给出的项目目录与 Agent 默认工作目录读取；\
             【输入索引】中给出绝对路径的产物/附件直接读取，未给出路径的按名称/ID 在上述目录下自行查找，不要等待我方再投递。\n\
             - 唯一交付出口是本任务的产出目录：把全部成果文件直接写入该目录（可拆多个文件）；\
             我方收到你的回复后会扫描该目录并主动注册为任务产物。\n\
             - 不要修改项目目录中的既有输入文件，也不要把产出写到产出目录之外。\n\
             - 最终回复用文字概述交付内容、关键结论与产出文件路径。\n",
        );
        if let Some(dir) = &self.project_dir {
            s.push_str(&format!("- 项目目录（只读输入）: {}\n", dir.display()));
        }
        if let Some(dir) = &self.task_dir {
            s.push_str(&format!("- 任务产出目录（写入交付）: {}\n", dir.display()));
        }
        s.push('\n');
        s
    }

    fn render_persona(&self) -> String {
        let mut s = String::from("【Agent 身份与人设】\n");
        if !self.agent_id.is_empty() {
            s.push_str(&format!("- Agent ID: {}\n", self.agent_id));
        }
        if let Some(persona) = &self.persona
            && !persona.trim().is_empty()
        {
            s.push_str(persona);
            s.push('\n');
        }
        s.push('\n');
        s
    }

    fn render_project(&self) -> String {
        let Some(project) = &self.project else {
            return String::new();
        };
        let po = &project.po;
        let mut s = String::from("【项目上下文】\n");
        s.push_str(&format!("- 项目ID: {}\n", po.id));
        s.push_str(&format!("- 项目名称: {}\n", po.name));
        if !po.description.is_empty() {
            s.push_str(&format!("- 项目描述（完整）:\n{}\n", po.description));
        }
        s.push_str(&format!("- 项目状态: {:?}\n", po.status));
        if !po.tags.trim().is_empty() {
            s.push_str(&format!("- 项目标签: {}\n", po.tags));
        }
        if let Some(owner) = po.owner_agent_id.as_deref().filter(|v| !v.is_empty()) {
            s.push_str(&format!("- 负责 Agent: {}\n", owner));
        }
        if !po.root_user_id.is_empty() {
            s.push_str(&format!("- 归属用户: {}\n", po.root_user_id));
        }
        if let Some(start) = po.start_at {
            s.push_str(&format!("- 启动时间: {}\n", format_datetime(start)));
        }
        if let Some(due) = po.due_at {
            s.push_str(&format!("- 截止时间: {}\n", format_datetime(due)));
        }
        if let Some(workflow) = po.workflow.as_deref().filter(|v| !v.trim().is_empty()) {
            s.push_str(&format!("- 项目运作流程:\n{}\n", workflow));
        }
        if let Some(guidance) = po.guidance.as_deref().filter(|v| !v.trim().is_empty()) {
            s.push_str(&format!("- 项目指导建议:\n{}\n", guidance));
        }
        if let Some(dir) = &self.project_dir {
            s.push_str(&format!(
                "- 项目目录（本项目全部输入材料与协作文件均在此目录下，按路径直接读取）: {}\n",
                dir.display()
            ));
        }
        s.push('\n');
        s
    }

    fn render_task(&self) -> String {
        let Some(task) = &self.task else {
            return String::new();
        };
        let po = &task.po;
        let mut s = String::from("【任务完整要求】\n");
        s.push_str(&format!("- 任务ID: {}\n", po.id));
        s.push_str(&format!("- 任务标题: {}\n", po.title));
        s.push_str(&format!("- 任务状态: {:?}\n", po.status));
        s.push_str(&format!("- 优先级: {}\n", po.priority));
        if !po.tags.trim().is_empty() {
            s.push_str(&format!("- 任务标签: {}\n", po.tags));
        }
        if !po.description.is_empty() {
            s.push_str(&format!("- 任务描述（完整要求）:\n{}\n", po.description));
        }
        if !po.acceptance_criteria.is_empty() {
            s.push_str(&format!(
                "- 验收标准（逐条对照自检）:\n{}\n",
                po.acceptance_criteria
            ));
        }
        if let Some(plan) = po
            .execution_plan
            .as_deref()
            .filter(|v| !v.trim().is_empty())
        {
            s.push_str(&format!("- 执行计划:\n{}\n", plan));
        }
        if let Some(result) = po
            .execution_result
            .as_deref()
            .filter(|v| !v.trim().is_empty())
        {
            s.push_str(&format!("- 已有执行结果:\n{}\n", result));
        }
        let deps = po.get_dependencies();
        if !deps.is_empty() {
            s.push_str(&format!("- 前置任务: {}\n", deps.join(", ")));
        }
        if let Some(due) = po.due_at {
            s.push_str(&format!("- 截止时间: {}\n", format_datetime(due)));
        }
        if let Some(dir) = &self.task_dir {
            s.push_str(&format!(
                "- 本任务产出目录: {}（把本任务的全部成果文件直接写入此目录，框架回扫后主动注册）\n",
                dir.display()
            ));
        }
        s.push('\n');
        s
    }

    fn render_dirs(&self) -> String {
        let mut s = String::from("【目录与路径约定】\n");
        if let Some(dir) = &self.project_dir {
            s.push_str(&format!(
                "- 项目目录（本项目全部输入材料与协作文件的根；未指定路径的产物在此查找）: {}\n",
                dir.display()
            ));
        }
        if let Some(dir) = &self.agent_workspace_dir {
            s.push_str(&format!(
                "- Agent 默认工作目录（未指定路径的产物也可在此查找）: {}\n",
                dir.display()
            ));
        }
        if let Some(dir) = &self.task_dir {
            s.push_str(&format!(
                "- 任务产出目录（唯一可写交付位置）: {}\n",
                dir.display()
            ));
        }
        if let Some(dir) = &self.inputs_dir {
            s.push_str(&format!(
                "- 超长正文落盘目录（框架生成，仅含完整正文指针文件）: {}\n",
                dir.display()
            ));
        }
        if let Some(dir) = &self.agent_dir {
            s.push_str(&format!("- Agent 私有根目录: {}\n", dir.display()));
        }
        if !self.input_refs.is_empty() {
            s.push_str("- 输入索引（仅提供路径线索，框架不复制文件）:\n");
            for (label, path) in &self.input_refs {
                match path {
                    Some(path) => s.push_str(&format!("  - {}：{}\n", label, path.display())),
                    None => s.push_str(&format!(
                        "  - {}：未提供确定路径，请到项目目录或 Agent 默认工作目录下按名称/ID 查找\n",
                        label
                    )),
                }
            }
        }
        s.push_str(
            "- 引导口径：确定路径直接按绝对路径读取；未给路径的产物/附件，到项目目录或 Agent 默认工作目录下按名称/ID 自行查找并读取全文。\n\n",
        );
        s
    }

    fn render_section(title: &str, items: &[String], note: &str) -> String {
        if items.is_empty() {
            return String::new();
        }
        let mut s = format!("【{}】\n", title);
        if !note.is_empty() {
            s.push_str(note);
        }
        for item in items {
            s.push_str(item);
            if !item.ends_with('\n') {
                s.push('\n');
            }
        }
        s.push('\n');
        s
    }

    fn apply_template(&self, system: &str, user: &str) -> String {
        let full = match (system.is_empty(), user.is_empty()) {
            (true, true) => String::new(),
            (true, false) => user.to_string(),
            (false, true) => system.to_string(),
            (false, false) => format!("{system}\n\n{user}"),
        };
        match &self.prompt_template {
            None => full,
            Some(template) => template
                .replace(PH_SYSTEM, system)
                .replace(PH_USER, user)
                .replace(PH_PROMPT, &full),
        }
    }
}

/// 允许派单侧按区块注入「全文或落盘路径指针」
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextSection {
    PriorMessages,
    Memory,
    Knowledge,
    Resource,
}

impl PromptBuilder for ExternalPromptBuilder {
    fn current_trace_id(&mut self, trace_id: &str) {
        self.trace_id = Some(trace_id.to_string());
    }

    fn system_prompt(&mut self, agent: &Agent) {
        self.agent_id = agent.po.id.clone();
        self.persona = Some(agent.to_system_prompt());
        // 外包 Agent 没有 Brain（agent.brain 恒为 None），模板唯一来源是 PO 的运行时配置
        self.prompt_template = agent
            .po
            .get_runtime_config()
            .external_config
            .and_then(|cfg| match cfg {
                ExternalAgentConfig::Cli {
                    prompt_template, ..
                } => prompt_template,
                ExternalAgentConfig::Remote { .. } => None,
            });
    }

    fn user_profile(&mut self, user: &UserPo) {
        self.user_profile = Some(user.to_basic_info_prompt());
    }

    fn project_context(&mut self, project: &Project) {
        self.project = Some(project.clone());
    }

    fn task_context(&mut self, task: &Task) {
        self.task = Some(task.clone());
    }

    /// 标准 workspace 注入映射到外包目录口径（无 task_dir 时由派单侧补充）
    fn workspace_context(
        &mut self,
        _default_workspace: String,
        _user_home: String,
        _user_shared_workspace: String,
        user_agent_workspace: Option<String>,
        agent_workspace: Option<String>,
        project_workspace: Option<String>,
    ) {
        self.project_dir = project_workspace.map(PathBuf::from);
        self.agent_dir = user_agent_workspace.or(agent_workspace).map(PathBuf::from);
    }

    fn prior_messages(
        &mut self,
        items: &[String],
        _scope: crate::models::prompt_builder::PriorMessageScope,
        _oldest_ts_ms: Option<i64>,
    ) {
        self.prior_messages = items.to_vec();
    }

    fn memory_recall(&mut self, items: &[String]) {
        self.memory_recall = items.to_vec();
    }

    fn retrieved_knowledge(&mut self, hits: &[String]) {
        self.knowledge = hits.to_vec();
    }

    fn set_resource_context_lines(&mut self, lines: Vec<String>) {
        self.resource_lines = lines;
    }

    fn current_message(&mut self, message: &Message) {
        self.current_message = Some(format!("【当前消息】\n{}\n", message.to_prompt()));
    }

    /// 外包 Agent 不共享我们的技能库与工具面，显式留空
    fn skills(&mut self, _skills: &[SkillPo]) {}

    /// 外包 Agent 不经过我方工具调用，显式留空
    fn tool_failures(&mut self, _failures: &[(String, u64)]) {}

    fn build(&self) -> String {
        let mut system = String::new();
        system.push_str(&self.render_contract());
        system.push_str(&self.render_persona());
        if let Some(profile) = &self.user_profile {
            system.push_str("【用户画像】\n");
            system.push_str(profile);
            system.push('\n');
        }
        system.push_str(&self.render_project());
        system.push_str(&self.render_task());
        system.push_str(&self.render_dirs());

        let mut user = String::new();
        user.push_str(&Self::render_section(
            "相关记忆",
            &self.memory_recall,
            "以下是已提前整理的相关记忆全文，供你直接参考：\n",
        ));
        user.push_str(&Self::render_section(
            "相关知识",
            &self.knowledge,
            "以下是已提前整理的相关知识全文，供你直接参考：\n",
        ));
        user.push_str(&Self::render_section(
            "前序消息",
            &self.prior_messages,
            "以下为完整前序消息（按时间正序，已一次性给出，无需再检索）：\n",
        ));
        user.push_str(&Self::render_section(
            "资源上下文",
            &self.resource_lines,
            "以下为本条消息引用的资源（路径见【输入索引】，确定路径直接读取，其余自行在项目目录或 Agent 默认工作目录下查找）：\n",
        ));
        if let Some(current) = &self.current_message {
            user.push_str(current);
            user.push('\n');
        }
        user.push_str(
            "【交付自检】\n\
             1. 对照【任务完整要求】中的描述与验收标准逐条核对；\n\
             2. 全部成果文件已写入【目录与路径约定】中的任务产出目录；\n\
             3. 回复中概述交付内容、关键结论与产出文件路径。\n",
        );
        if let Some(trace_id) = &self.trace_id {
            user.push_str(&format!("- 派单编号(trace_id): {}\n", trace_id));
        }
        self.apply_template(&system, &user)
    }
}

#[cfg(test)]
#[path = "external_tests.rs"]
mod tests;
