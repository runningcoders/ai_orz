//! Runtime Awakening 类型定义
//!
//! 只保留存活类型：思考场景选项 [`ThinkingOptions`] 与配置解析 [`config_resolve`]。
//! 旧图引擎的 `ThinkLoopParams` / `ThinkLoopResult` / `ThinkLoopProgress` / `WakeUsage` /
//! `RoundDigest` 已随图引擎下线移除（T2 对照后删）。

use common::enums::ThinkingScene;

// ==================== 思考场景与选项 ====================

/// 从系统配置 + Agent runtime_config 解析思考轮次和超时
///
/// 优先级：Agent runtime_config（非 0）> 系统配置 [agent] > 硬编码兜底
pub(crate) mod config_resolve {
    use crate::config;
    use crate::models::agent::Agent;

    /// 单次唤醒的思考**总**轮次上限（跨压缩 / 跨周期累计）
    ///
    /// 这里是「轮次预算」的唯一解析入口：awaken 主链把它当作整次唤醒的天花板，
    /// 每个周期的可用量 = 该值 − 已消耗（见 [`WakeUsage`]）。
    pub fn max_thinking_rounds(agent: &Agent) -> usize {
        let rc = agent.po.get_runtime_config();
        if rc.max_thinking_rounds > 0 {
            return rc.max_thinking_rounds;
        }
        config::get().agent.max_thinking_rounds
    }

    /// 收尾总结阶段最大思考轮次（轮次耗尽后的「给用户一个交代」那一段）
    ///
    /// 消费者是 `CompactNode(with_user_reply=true)`：它复用压缩场景的 prompt 与
    /// 工具白名单，但预算是独立的一份 —— 用户看到的「总结轮次」配置项指的就是这里。
    pub fn summary_max_rounds(agent: &Agent) -> usize {
        let rc = agent.po.get_runtime_config();
        if rc.summary_max_rounds > 0 {
            return rc.summary_max_rounds;
        }
        config::get().agent.summary_max_rounds
    }

    /// 记忆分流阈值（首尾文本估算 token 数，仅兜底维度）
    ///
    /// 与链路复杂度并列在 OR 策略组里，任一达标才交给 LLM 压缩。
    /// `AgentRuntimeConfig` 里显式填 0 才表示「跟随系统配置」，
    /// 0 不是「关闭压缩」。
    pub fn compaction_threshold_tokens(agent: &Agent) -> usize {
        let rc = agent.po.get_runtime_config();
        if rc.compaction_threshold_tokens > 0 {
            return rc.compaction_threshold_tokens;
        }
        config::get().agent.compaction_threshold_tokens
    }

    /// 正常唤醒默认注入的前序消息条数（有消息链时含链头）
    pub fn prior_messages_limit(agent: &Agent) -> usize {
        let rc = agent.po.get_runtime_config();
        if rc.prior_messages_limit > 0 {
            return rc.prior_messages_limit;
        }
        let limit = config::get().agent.prior_messages_limit;
        if limit > 0 {
            limit
        } else {
            common::config::DEFAULT_PRIOR_MESSAGES_LIMIT
        }
    }

    /// 正常唤醒按当前消息语义召回的短期记忆条数
    pub fn memory_recall_top_k(agent: &Agent) -> usize {
        let rc = agent.po.get_runtime_config();
        if rc.memory_recall_top_k > 0 {
            return rc.memory_recall_top_k;
        }
        let top_k = config::get().agent.memory_recall_top_k;
        if top_k > 0 {
            top_k
        } else {
            common::config::DEFAULT_MEMORY_RECALL_TOP_K
        }
    }
}

// ==================== 场景选项 ====================

/// 唤醒/沉睡的统一选项
///
/// 用于在不同场景传递业务上下文和场景标识，避免频繁修改方法签名。
/// awaken 和 sleep_and_settle 都接收此结构体，scene 字段决定工具过滤行为。
///
/// # 字段说明
/// - `scene`：场景标识（Awaken/Settle/Summary），决定工具过滤行为
/// - `project` / `task`：awaken 场景下，消息关联的项目/任务实体，注入 prompt 作为业务上下文
/// - `max_thinking_rounds`：awaken 场景最大思考轮次（跨压缩累计），None 时取系统配置 `[agent].max_thinking_rounds`（默认 365）
/// - `user_profile`：用户画像（消息发送者的 UserPo，含自述偏好，注入 Prompt 的【用户画像】区块）
#[derive(Debug, Clone, Default)]
pub struct ThinkingOptions {
    /// 场景标识
    pub scene: ThinkingScene,
    /// 消息关联的项目实体（awaken 场景使用）
    pub project: Option<crate::models::project::Project>,
    /// 消息关联的任务实体（awaken 场景使用）
    pub task: Option<crate::models::task::Task>,
    /// 最大思考轮次（跨压缩累计），None 时使用默认值 90
    pub max_thinking_rounds: Option<usize>,
    /// 用户画像（消息发送者的 UserPo，awaken 场景注入【用户画像】区块）
    pub user_profile: Option<crate::models::user::UserPo>,
    /// 本轮动态指引的统一注入口（思考链路复用）
    ///
    /// 目前由两块产出，按顺序拼接：`message_route_policy::ReplyObligation`
    /// （本条要不要回、Final 只能用哪两种形态）+ `pkg/collaboration_pressure`
    /// （协作链深 / 疲劳度 / 施压话术）。渲染为 User 消息末尾的 append-only
    /// 独立区块，紧贴「请输出本轮结果」。**不并入【资源上下文】、不进 System、
    /// 不进消息正文/历史**——内容每轮都可能变化，前移会作废其后全部 prefix
    /// cache 命中。空集合不改变原有装配（用户 ↔ Agent 主流对话零变化）。
    pub turn_guidance_lines: Vec<String>,
}

impl ThinkingOptions {
    /// 创建唤醒场景的选项
    pub fn new() -> Self {
        Self::default()
    }

    /// 创建指定场景的选项
    pub fn for_scene(scene: ThinkingScene) -> Self {
        Self {
            scene,
            ..Default::default()
        }
    }

    /// 设置项目上下文
    pub fn with_project(mut self, project: crate::models::project::Project) -> Self {
        self.project = Some(project);
        self
    }

    /// 设置任务上下文
    pub fn with_task(mut self, task: crate::models::task::Task) -> Self {
        self.task = Some(task);
        self
    }

    /// 设置最大思考轮次
    pub fn with_max_thinking_rounds(mut self, max_rounds: usize) -> Self {
        self.max_thinking_rounds = Some(max_rounds);
        self
    }

    /// 设置用户画像（消息发送者的 UserPo）
    pub fn with_user_profile(mut self, user: crate::models::user::UserPo) -> Self {
        self.user_profile = Some(user);
        self
    }

    /// 设置本轮动态指引行（渲染为 User 消息末尾的 append-only 独立区块）
    pub fn with_turn_guidance_lines(mut self, lines: Vec<String>) -> Self {
        self.turn_guidance_lines = lines;
        self
    }

    /// 获取有效最大思考轮次（None 时取系统配置 [agent].max_thinking_rounds）
    pub fn effective_max_rounds(&self) -> usize {
        self.max_thinking_rounds
            .unwrap_or_else(|| crate::config::get().agent.max_thinking_rounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::agent::{Agent, AgentPo};

    fn agent_with_limits(prior: usize, recall: usize) -> Agent {
        let mut po = AgentPo::new(
            "test".to_string(),
            vec![],
            String::new(),
            vec![],
            String::new(),
            String::new(),
            "user_1".to_string(),
        );
        let mut rc = po.get_runtime_config();
        rc.prior_messages_limit = prior;
        rc.memory_recall_top_k = recall;
        po.set_runtime_config(&rc);
        Agent {
            po,
            brain: None,
            tools: Vec::new(),
            skills: Vec::new(),
            runtime_info: None,
            stats: None,
            model_call_stats: None,
            search_match: None,
        }
    }

    #[test]
    fn config_resolve_agent_override_wins() {
        let agent = agent_with_limits(9, 7);
        assert_eq!(config_resolve::prior_messages_limit(&agent), 9);
        assert_eq!(config_resolve::memory_recall_top_k(&agent), 7);
    }

    /// 0 = 跟随系统：Agent 默认值必须是 0，兜底常量必须是 6 / 3。
    /// 不直接调 config_resolve 的 0 分支——它读全局配置，未初始化的测试环境会 panic。
    #[test]
    fn config_resolve_zero_means_follow_system() {
        let rc = crate::models::agent::AgentRuntimeConfig::default();
        assert_eq!(rc.prior_messages_limit, 0);
        assert_eq!(rc.memory_recall_top_k, 0);
        assert_eq!(common::config::DEFAULT_PRIOR_MESSAGES_LIMIT, 6);
        assert_eq!(common::config::DEFAULT_MEMORY_RECALL_TOP_K, 3);
    }
}
