use crate::models::cortex_types::TokenUsage;
use crate::pkg::aop::Event;
use common::enums::EventTopic;
use serde::{Deserialize, Serialize};

/// 每轮 think 事件（记录轮次、耗时、是否触发工具调用、token 用量）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThinkRoundEvent {
    pub event_id: String,
    pub agent_id: String,
    pub trace_id: String,
    /// "awaken" 或 "settle"
    pub scene: String,
    /// 第几轮（从 0 开始）
    pub round_number: usize,
    /// 本轮 think 耗时（毫秒）
    pub duration_ms: u64,
    /// 是否触发了工具调用
    pub has_tool_calls: bool,
    /// 工具调用数量
    pub tool_call_count: usize,
    /// 模型提供商 ID（Local agent 有值，外部 agent 为 None）
    pub model_provider_id: Option<String>,
    /// 模型名称
    pub model_name: Option<String>,
    /// 输入 token 数
    pub tokens_input: u64,
    /// 输出 token 数
    pub tokens_output: u64,
    /// 总 token 数
    pub total_tokens: u64,
    /// 提示缓存命中的输入 token 数（provider 未上报时为 0）
    pub cached_tokens: u64,
    /// 思考/推理消耗的输出 token 数（provider 未上报时为 0）
    pub reasoning_tokens: u64,
    /// 上下文压缩阈值（prompt token 数，与 `ContextOverflowPolicy` 同源；0 = 未配置）
    ///
    /// `tokens_input` 就是本轮实际送进模型的 prompt token 数（= 前端上下文水位），
    /// 阈值单独带出，让专注浮层收到 `agent.think.round` 即可一次刷新「水位 + 分母」，
    /// 不必等下一次 30s 的 Agent 接口轮询。与 `AgentRuntimeInfo` 同源、纯内存。
    #[serde(default)]
    pub context_length_threshold: u64,
    /// 组织 ID
    pub organization_id: Option<String>,
    /// 用户 ID
    pub user_id: Option<String>,
    /// 任务 ID
    pub task_id: Option<String>,
    /// 项目 ID
    pub project_id: Option<String>,
    pub created_at: i64,
}

impl ThinkRoundEvent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        agent_id: &str,
        trace_id: &str,
        scene: &str,
        round_number: usize,
        duration_ms: u64,
        has_tool_calls: bool,
        tool_call_count: usize,
    ) -> Self {
        Self {
            event_id: common::id::TimeId::generate().to_string(),
            agent_id: agent_id.to_string(),
            trace_id: trace_id.to_string(),
            scene: scene.to_string(),
            round_number,
            duration_ms,
            has_tool_calls,
            tool_call_count,
            model_provider_id: None,
            model_name: None,
            tokens_input: 0,
            tokens_output: 0,
            total_tokens: 0,
            cached_tokens: 0,
            reasoning_tokens: 0,
            context_length_threshold: 0,
            organization_id: None,
            user_id: None,
            task_id: None,
            project_id: None,
            created_at: common::constants::utils::current_timestamp_ms(),
        }
    }

    /// 链式设置模型提供商信息 + token 用量
    ///
    /// 收 `&TokenUsage` 而非散装的 u64：明细字段（缓存命中 / 思考开销）加入后
    /// 再逐个传参会让签名持续膨胀，且调用侧容易漏传某一路。
    pub fn with_model_usage(
        mut self,
        model_provider_id: Option<String>,
        model_name: Option<String>,
        usage: &TokenUsage,
    ) -> Self {
        self.model_provider_id = model_provider_id;
        self.model_name = model_name;
        self.tokens_input = usage.input_tokens;
        self.tokens_output = usage.output_tokens;
        self.total_tokens = usage.total();
        self.cached_tokens = usage.cached_tokens;
        self.reasoning_tokens = usage.reasoning_tokens;
        self
    }

    /// 链式设置上下文压缩阈值（0 = 未配置，前端据此退化为纯读数）
    ///
    /// 与 `tokens_input` 一起构成专注浮层所需的「水位 + 分母」，`ThinkRoundWire`
    /// 同步反序列化该字段；缺省 0 时老事件仍可正常消费。
    pub fn with_context_threshold(mut self, threshold: u64) -> Self {
        self.context_length_threshold = threshold;
        self
    }

    /// 链式设置上下文信息（组织/用户/任务/项目）
    pub fn with_context(
        mut self,
        organization_id: Option<String>,
        user_id: Option<String>,
        task_id: Option<String>,
        project_id: Option<String>,
    ) -> Self {
        self.organization_id = organization_id;
        self.user_id = user_id;
        self.task_id = task_id;
        self.project_id = project_id;
        self
    }
}

impl Event for ThinkRoundEvent {
    fn kind(&self) -> EventTopic {
        EventTopic::AgentThinkRound
    }

    fn id(&self) -> &str {
        &self.event_id
    }

    fn order_key(&self) -> &str {
        &self.agent_id
    }

    fn created_at(&self) -> i64 {
        self.created_at
    }
}

#[cfg(test)]
mod tests {
    use super::ThinkRoundEvent;

    #[test]
    fn context_threshold_defaults_to_zero_and_round_trips() {
        let event = ThinkRoundEvent::new("a", "t", "awaken", 0, 10, false, 0);
        assert_eq!(event.context_length_threshold, 0, "缺省=未配置");

        let with = event.with_context_threshold(180_000);
        assert_eq!(with.context_length_threshold, 180_000);

        // serde(default)：老事件缺该字段也能反序列化，前端据此回落轮询阈值
        let json = serde_json::to_string(&with).expect("serialize");
        let back: ThinkRoundEvent = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.context_length_threshold, 180_000);

        let mut obj: serde_json::Value = serde_json::from_str(&json).expect("value");
        obj.as_object_mut()
            .expect("object")
            .remove("context_length_threshold");
        let legacy: ThinkRoundEvent = serde_json::from_value(obj).expect("legacy event");
        assert_eq!(legacy.context_length_threshold, 0, "老事件缺字段按 0 处理");
    }
}
