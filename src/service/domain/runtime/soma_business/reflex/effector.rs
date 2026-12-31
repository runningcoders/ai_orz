//! 反射输出效应器：把会话产出的 `ReflexOutput` 动作发布到 AOP 输出主题
//!
//! 输出事实由会话（[`ReflexSession`](super::processor::ReflexSession)）生成，效应器
//! 只负责投递：`agent.reflex.output` 由 `ReflexOutputProducer` 独占，下游
//! `focus_live` 订阅转 SSE。输入输出句柄由宿主注入，效应器不直接取全局单例。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::error::Result;

use crate::pkg::RequestContext;
use crate::pkg::aop::EventSink;
use crate::service::domain::runtime::soma::{Effector, SomaRun};
use crate::service::domain::runtime::soma_business::OrganismAction;

/// 反射输出投影效应器
pub struct ReflexOutputEffector {
    output_sink: Arc<Mutex<Option<EventSink>>>,
}

impl ReflexOutputEffector {
    pub(crate) fn new(output_sink: Arc<Mutex<Option<EventSink>>>) -> Self {
        Self { output_sink }
    }
}

#[async_trait]
impl Effector<OrganismAction> for ReflexOutputEffector {
    fn name(&self) -> &str {
        "reflex-output-effector"
    }

    fn supports(&self, action: &OrganismAction) -> bool {
        matches!(action, OrganismAction::ReflexOutput { .. })
    }

    async fn execute(&self, _run: &SomaRun, action: OrganismAction) -> Result<()> {
        let OrganismAction::ReflexOutput { event } = action else {
            return Ok(());
        };
        let sink = self
            .output_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(sink) = sink else {
            return Ok(());
        };
        // 事件本身带 agent_id 与最小载荷；发布 ctx 用系统身份即可（与旧 executor 同口径）
        let ctx = RequestContext::new_system();
        sink.emit(&ctx, event).await
    }
}
