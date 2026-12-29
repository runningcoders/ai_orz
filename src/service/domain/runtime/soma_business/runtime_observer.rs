//! 思考运行态观察者：把中枢 Run / 轮次 / 工具事实同步到运行态管理器
//!
//! 消费层用 `AgentRuntimeStateManager` 渲染「思考中」快照（轮次 / token / 工具数 /
//! 上下文水位 / 在飞行动）并承接 `cancel_thinking` 桥接。中枢本身不认识运行态，
//! 由本观察者旁路订阅事件补齐：
//! - `RunStarted`（Think 通路）：登记 [`AgentThinkRuntime`] 与上下文阈值；
//! - `ActionEmitted(ThinkRound)`：累加 token / 工具数并上报轮次快照；
//! - `ToolDispatched` / `ToolReplied`：维护在飞工具槽（取消提示消息读它）；
//! - `RunFinished`：标记完成（取消时置取消态）。
//!
//! 所有写入都是内存操作（同步、快速），符合观察者非阻塞要求。

use crate::pkg::agent_runtime_state::{
    AgentRuntimeStateManager, AgentThinkRuntime, InFlightAction,
};
use crate::service::domain::runtime::soma::{Lane, Observer, RunEnd, SomaEvent};
use crate::service::domain::runtime::soma_business::{OrganismAction, OrganismSignal};
use common::enums::{AgentRuntimeMode, ThinkingScene};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// 思考运行态观察者（按 Run 维护累计用量）
pub struct ThinkRuntimeObserver {
    max_rounds: usize,
    context_threshold: u64,
    runs: Mutex<HashMap<String, RunState>>,
}

struct RunState {
    runtime: Arc<AgentThinkRuntime>,
    input_tokens: u64,
    output_tokens: u64,
    total_tool_calls: usize,
}

impl ThinkRuntimeObserver {
    /// `max_rounds` / `context_threshold` 与装配时给思考会话的口径保持一致
    pub fn new(max_rounds: usize, context_threshold: u64) -> Self {
        Self {
            max_rounds,
            context_threshold,
            runs: Mutex::new(HashMap::new()),
        }
    }

    fn run_state(&self, run_id: &str) -> Option<Arc<AgentThinkRuntime>> {
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
            .map(|state| state.runtime.clone())
    }
}

/// 入参摘要预览（截断到 200 字符，与运行态「最近一次行动」展示口径一致）
fn args_preview(arguments: &serde_json::Value) -> String {
    let text = arguments.to_string();
    if text.chars().count() <= 200 {
        return text;
    }
    let cut: String = text.chars().take(200).collect();
    format!("{cut}…")
}

impl Observer<OrganismSignal, OrganismAction> for ThinkRuntimeObserver {
    fn name(&self) -> &str {
        "think-runtime-observer"
    }

    fn observe(&self, event: &SomaEvent<'_, OrganismSignal, OrganismAction>) {
        match event {
            SomaEvent::RunStarted { lane, run } => {
                if *lane != Lane::Think {
                    return;
                }
                let runtime = Arc::new(AgentThinkRuntime::new(
                    run.agent_id.clone(),
                    run.run_id.clone(),
                ));
                let manager = AgentRuntimeStateManager::global();
                manager.set_think_runtime_in(
                    &run.agent_id,
                    AgentRuntimeMode::Standard,
                    runtime.clone(),
                );
                manager.record_context_length_threshold_in(
                    &run.agent_id,
                    AgentRuntimeMode::Standard,
                    self.context_threshold,
                );
                self.runs.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    run.run_id.clone(),
                    RunState {
                        runtime,
                        input_tokens: 0,
                        output_tokens: 0,
                        total_tool_calls: 0,
                    },
                );
            }
            SomaEvent::ActionEmitted { run, action } => {
                let OrganismAction::ThinkRound {
                    round,
                    tool_call_count,
                    usage,
                    ..
                } = action
                else {
                    return;
                };
                let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
                let Some(state) = runs.get_mut(&run.run_id) else {
                    return;
                };
                state.input_tokens = state.input_tokens.saturating_add(usage.input_tokens);
                state.output_tokens = state.output_tokens.saturating_add(usage.output_tokens);
                state.total_tool_calls = state.total_tool_calls.saturating_add(*tool_call_count);
                // Soma 慢通路当前只在 awaken 场景启动（settle 仍走旧唤醒链路）
                state.runtime.report_round(
                    &run.run_id,
                    ThinkingScene::Awaken,
                    round + 1,
                    self.max_rounds,
                    state.input_tokens,
                    state.output_tokens,
                    state.input_tokens.saturating_add(state.output_tokens),
                    state.total_tool_calls,
                );
                drop(runs);
                AgentRuntimeStateManager::global().record_context_length_in(
                    &run.agent_id,
                    AgentRuntimeMode::Standard,
                    usage.input_tokens,
                );
            }
            SomaEvent::ToolDispatched { run, call, .. } => {
                let OrganismSignal::ToolCall {
                    call_id,
                    tool_name,
                    arguments,
                } = call
                else {
                    return;
                };
                let Some(runtime) = self.run_state(&run.run_id) else {
                    return;
                };
                runtime.set_in_flight(InFlightAction {
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    args_preview: args_preview(arguments),
                    started_at: common::constants::utils::current_timestamp_ms() as u64,
                });
            }
            SomaEvent::ToolReplied { run, result, .. } => {
                let OrganismSignal::ToolResult { call_id, .. } = result else {
                    return;
                };
                if let Some(runtime) = self.run_state(&run.run_id) {
                    runtime.clear_in_flight(call_id);
                }
            }
            SomaEvent::RunFinished { run, end, .. } => {
                let state = self
                    .runs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&run.run_id);
                if let Some(state) = state {
                    if *end == RunEnd::Cancelled {
                        state.runtime.cancel();
                    } else {
                        state.runtime.finish();
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "runtime_observer_tests.rs"]
mod tests;
