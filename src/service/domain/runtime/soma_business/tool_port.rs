//! 工具端口实现：把中枢派发的 `ToolCall` 落到 Agent 绑定的工具并回投结果信号
//!
//! 模型回传的是由工具 id 派生的 wire 名称（`to_wire_tool_name`），由 [`AgentTools`]
//! 目录快照解析回工具实体；执行入口按控制模式分派（Auto → `call_tool`，
//! Manual → `dispatch_manual_tool`），失败统一转为 `Error: ...` 文本结果回投，
//! 保证会话永远等得到回执。

use crate::models::cortex_types::ToolDescriptor;
use crate::models::tool::{Tool, ToolExecutionResult};
use crate::pkg::RequestContext;
use crate::service::domain::runtime::soma::{SomaRun, ToolPort};
use crate::service::domain::runtime::soma_business::OrganismSignal;
use crate::service::domain::runtime::{RuntimeDomainImpl, RuntimeToolExecution};
use async_trait::async_trait;
use common::enums::ControlMode;
use common::error::Result;
use serde_json::Value;
use std::sync::Arc;

/// 工具执行端口（业务抽象）：按已定位的工具实体执行一次调用
#[async_trait]
pub trait ToolRunner: Send + Sync + 'static {
    /// 执行一次工具调用（实现按工具控制模式选择入口）
    async fn run(
        &self,
        ctx: RequestContext,
        tool: &Tool,
        args: Value,
    ) -> Result<ToolExecutionResult>;
}

/// Runtime Domain 执行适配：Auto → `call_tool`，Manual → `dispatch_manual_tool`
#[async_trait]
impl ToolRunner for RuntimeDomainImpl {
    async fn run(
        &self,
        ctx: RequestContext,
        tool: &Tool,
        args: Value,
    ) -> Result<ToolExecutionResult> {
        match tool.po.control_mode {
            ControlMode::Auto => {
                <RuntimeDomainImpl as RuntimeToolExecution>::call_tool(self, ctx, tool, args).await
            }
            ControlMode::Manual => {
                <RuntimeDomainImpl as RuntimeToolExecution>::dispatch_manual_tool(
                    self, ctx, tool, args,
                )
                .await
            }
        }
    }
}

/// Agent 工具目录快照（模型 wire 名称 ↔ 工具实体）
pub struct AgentTools {
    tools: Vec<Arc<Tool>>,
}

impl AgentTools {
    /// 由已加载的工具列表构建只读快照
    pub fn new(tools: Vec<Tool>) -> Self {
        Self {
            tools: tools.into_iter().map(Arc::new).collect(),
        }
    }

    /// 模型可见的工具描述符（wire 名称由工具 id 派生）
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.tools
            .iter()
            .map(|tool| ToolDescriptor::from(tool.as_ref()))
            .collect()
    }

    /// 按模型回传的 wire 名称定位工具实体
    pub fn resolve(&self, wire_name: &str) -> Option<&Tool> {
        self.tools
            .iter()
            .find(|tool| common::llm_schema::to_wire_tool_name(&tool.po.id) == wire_name)
            .map(|tool| tool.as_ref())
    }

    /// 工具数量
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// 是否没有绑定任何工具
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}

/// 工具端口：`OrganismSignal::ToolCall` → 执行 → `OrganismSignal::ToolResult`
pub struct RuntimeToolPort {
    tools: Arc<AgentTools>,
    runner: Arc<dyn ToolRunner>,
}

impl RuntimeToolPort {
    /// 绑定工具目录与执行入口
    pub fn new(tools: Arc<AgentTools>, runner: Arc<dyn ToolRunner>) -> Self {
        Self { tools, runner }
    }
}

#[async_trait]
impl ToolPort<OrganismSignal> for RuntimeToolPort {
    fn name(&self) -> &str {
        "runtime-tool-port"
    }

    fn supports(&self, call: &OrganismSignal) -> bool {
        matches!(call, OrganismSignal::ToolCall { .. })
    }

    async fn execute(&self, run: &SomaRun, call: OrganismSignal) -> Result<Option<OrganismSignal>> {
        let OrganismSignal::ToolCall {
            call_id,
            tool_name,
            arguments,
        } = call
        else {
            return Ok(None);
        };
        let Some(tool) = self.tools.resolve(&tool_name) else {
            return Ok(Some(OrganismSignal::tool_result(
                call_id,
                format!("Error: tool {tool_name} not found"),
                true,
            )));
        };
        let signal = match self.runner.run(run.ctx.clone(), tool, arguments).await {
            Ok(result) => {
                // 本轮产出收集：产出型工具（建附件 / 建产物）返回的 id 随结果一起
                // 回投发起会话，供 final 正文查漏补缺（非产出型工具返回空，零开销）。
                let produced = crate::service::domain::runtime::collected::collect_produced(
                    &tool.po.id,
                    &result.result,
                );
                OrganismSignal::tool_result_with_produced(
                    call_id,
                    format!("{}", result.result),
                    false,
                    produced,
                )
            }
            Err(e) => OrganismSignal::tool_result(call_id, format!("Error: {e}"), true),
        };
        Ok(Some(signal))
    }
}

#[cfg(test)]
#[path = "tool_port_tests.rs"]
mod tests;
