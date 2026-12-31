//! 有机体装配器（组合根）：把业务组件按契约注册进中枢
//!
//! 装配结果 [`Organism`] 绑定一个 Agent：持有不可变的共享中枢与消息推送入口，
//! 传感器有状态（独占推送通道与拉取上下文），一次装配启动一个
//! [`SomaSystem`] 常驻实例；多 Agent 请各自装配。传感器（消息入口）随实例
//! 启动拉起，中枢待命，信号入场后才唤醒对应通路的 Run。

use crate::models::cortex_types::ModelCallOptions;
use crate::pkg::RequestContext;
use crate::service::domain::runtime::soma::{
    Effector, Guard, Lane, Observer, Soma, SomaSystem, ToolPort,
};
use crate::service::domain::runtime::soma_business::compaction::TurnMemory;
use crate::service::domain::runtime::soma_business::voice::{
    RuntimeVoiceMouth, RuntimeVoiceTurnCommitter, VoiceEarState, VoiceMouthProvider,
    VoiceOutputEffector, VoiceProcessor, VoiceTurnEffector,
};
use crate::service::domain::runtime::soma_business::{
    MessageIngress, MessageSensor, OrganismAction, OrganismRouter, OrganismSignal, ThinkBrain,
    ThinkContext, ThinkProcessor,
};
use common::error::{Result, err};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 装配完成的有机器官（中枢 + 消息推送入口）
pub struct Organism {
    soma: Arc<Soma<OrganismSignal, OrganismAction>>,
    ingress: MessageIngress,
    /// 耳运行态（`Lane::Voice` 的槽位容器；通话装配把槽位装进来）
    voice_state: Arc<VoiceEarState>,
    started: AtomicBool,
}

impl Organism {
    /// 共享中枢装配体
    pub fn soma(&self) -> Arc<Soma<OrganismSignal, OrganismAction>> {
        self.soma.clone()
    }

    /// 消息推送入口（投递已落库消息，经消息传感器进入中枢）
    pub fn ingress(&self) -> MessageIngress {
        self.ingress.clone()
    }

    /// 耳运行态（`Lane::Voice` 的槽位容器；宿主 `voice_ear` 用它装入通话槽位）
    pub fn voice_state(&self) -> Arc<VoiceEarState> {
        self.voice_state.clone()
    }

    /// 为 Agent 启动常驻实例（拉起传感器，中枢待命）；每个 Organism 只能启动一次
    pub fn start(
        &self,
        agent_id: impl Into<String>,
        scene: impl Into<String>,
        ctx: RequestContext,
    ) -> Result<SomaSystem<OrganismSignal, OrganismAction>> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err(err!(Conflict, "有机体实例已启动"));
        }
        let result = SomaSystem::start(agent_id, scene, ctx, self.soma.clone());
        if result.is_err() {
            self.started.store(false, Ordering::SeqCst);
        }
        result
    }
}

/// 有机体装配器
pub struct OrganismAssembler {
    context: Arc<dyn ThinkContext>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    max_rounds: Option<usize>,
    context_threshold: Option<u64>,
    summary_max_rounds: Option<usize>,
    turn_memory: Option<Arc<dyn TurnMemory>>,
    tool_port: Option<Arc<dyn ToolPort<OrganismSignal>>>,
    effectors: Vec<Arc<dyn Effector<OrganismAction>>>,
    guards: Vec<Arc<dyn Guard<OrganismSignal>>>,
    observers: Vec<Arc<dyn Observer<OrganismSignal, OrganismAction>>>,
    message_capacity: Option<usize>,
    voice_state: Option<Arc<VoiceEarState>>,
    voice_mouth: Option<Arc<dyn VoiceMouthProvider>>,
}

impl OrganismAssembler {
    /// 创建装配器（思考上下文端口 + 大脑流式端口为必需组件）
    pub fn new(context: Arc<dyn ThinkContext>, brain: Arc<dyn ThinkBrain>) -> Self {
        Self {
            context,
            brain,
            options: ModelCallOptions::default(),
            max_rounds: None,
            context_threshold: None,
            summary_max_rounds: None,
            turn_memory: None,
            tool_port: None,
            effectors: Vec::new(),
            guards: Vec::new(),
            observers: Vec::new(),
            message_capacity: None,
            voice_state: None,
            voice_mouth: None,
        }
    }

    /// 注入耳运行态（`Lane::Voice` 常驻会话 + `VoiceTurn` 提交效应器随之注册）
    pub fn voice_state(mut self, state: Arc<VoiceEarState>) -> Self {
        self.voice_state = Some(state);
        self
    }

    /// 注入下行「口」器官的嘴巴端口（测试替身；不注入则用生产 `RuntimeVoiceMouth`）
    pub fn voice_mouth(mut self, mouth: Arc<dyn VoiceMouthProvider>) -> Self {
        self.voice_mouth = Some(mouth);
        self
    }

    /// 模型调用参数（思考强度等）
    pub fn options(mut self, options: ModelCallOptions) -> Self {
        self.options = options;
        self
    }

    /// 单次 Run 最大思考轮次（超过后会话安全收尾，不再发起新一轮模型调用）
    pub fn max_rounds(mut self, max_rounds: usize) -> Self {
        self.max_rounds = Some(max_rounds);
        self
    }

    /// 上下文溢出压缩阈值（输入 token；0 = 不启用）
    pub(crate) fn context_threshold(mut self, threshold: u64) -> Self {
        self.context_threshold = Some(threshold);
        self
    }

    /// 轮次耗尽收尾的总结轮次预算
    pub(crate) fn summary_max_rounds(mut self, rounds: usize) -> Self {
        self.summary_max_rounds = Some(rounds);
        self
    }

    /// 注入收尾记忆端口（压缩落库 / 轻量记账 / 归档分流）
    pub(crate) fn turn_memory(mut self, memory: Arc<dyn TurnMemory>) -> Self {
        self.turn_memory = Some(memory);
        self
    }

    /// 注册工具端口（不注册时模型仍可下发工具，但工具调用会收到失败回执）
    pub fn tool_port(mut self, port: Arc<dyn ToolPort<OrganismSignal>>) -> Self {
        self.tool_port = Some(port);
        self
    }

    /// 追加效应器（动作按注册顺序匹配第一个支持的效应器）
    pub fn effector(mut self, effector: Arc<dyn Effector<OrganismAction>>) -> Self {
        self.effectors.push(effector);
        self
    }

    /// 追加门控组件（按注册顺序执行）
    pub fn guard(mut self, guard: Arc<dyn Guard<OrganismSignal>>) -> Self {
        self.guards.push(guard);
        self
    }

    /// 追加中枢观察者
    pub fn observer(mut self, observer: Arc<dyn Observer<OrganismSignal, OrganismAction>>) -> Self {
        self.observers.push(observer);
        self
    }

    /// 消息传感器推送入口容量（默认 [`DEFAULT_MESSAGE_INGRESS_CAPACITY`]）
    ///
    /// [`DEFAULT_MESSAGE_INGRESS_CAPACITY`]:
    ///     crate::service::domain::runtime::soma_business::DEFAULT_MESSAGE_INGRESS_CAPACITY
    pub fn message_capacity(mut self, capacity: usize) -> Self {
        self.message_capacity = Some(capacity);
        self
    }

    /// 构建中枢与消息入口
    pub fn build(self) -> Result<Organism> {
        let (sensor, ingress) = match self.message_capacity {
            Some(capacity) => MessageSensor::with_capacity(capacity),
            None => MessageSensor::new(),
        };
        let mut processor = ThinkProcessor::new(self.context, self.brain, self.options);
        if let Some(max_rounds) = self.max_rounds {
            processor = processor.with_max_rounds(max_rounds);
        }
        if let Some(threshold) = self.context_threshold {
            processor = processor.with_context_threshold(threshold);
        }
        if let Some(rounds) = self.summary_max_rounds {
            processor = processor.with_summary_max_rounds(rounds);
        }
        if let Some(memory) = self.turn_memory {
            processor = processor.with_turn_memory(memory);
        }
        let voice_state = self
            .voice_state
            .unwrap_or_else(|| Arc::new(VoiceEarState::new()));
        let voice_mouth: Arc<dyn VoiceMouthProvider> = self
            .voice_mouth
            .unwrap_or_else(|| Arc::new(RuntimeVoiceMouth::new()));
        let mut builder = Soma::<OrganismSignal, OrganismAction>::builder()
            .router(Arc::new(OrganismRouter))
            .processor(Lane::Think, Arc::new(processor))
            .processor(
                Lane::Voice,
                Arc::new(VoiceProcessor::new(voice_state.clone())),
            )
            .effector(Arc::new(VoiceTurnEffector::new(Arc::new(
                RuntimeVoiceTurnCommitter::new(),
            ))))
            // 下行「口」器官：`ThinkDelta` → 句读 → TTS 流（逐块帧）。
            // 注册位置必须在 `self.effectors`（含 `ThinkOutputEffector`，它声明支持
            // `ThinkDelta` 但是 no-op）之前——中枢动作派发是「第一个 supports 独占」；
            // 排后面则 ThinkDelta 被投影效应器吃掉，口再也收不到 token。
            .effector(Arc::new(VoiceOutputEffector::new(
                voice_mouth,
                voice_state.clone(),
            )))
            .sensor(Arc::new(sensor));
        if let Some(port) = self.tool_port {
            builder = builder.tool(port);
        }
        for guard in self.guards {
            builder = builder.guard(guard);
        }
        for effector in self.effectors {
            builder = builder.effector(effector);
        }
        for observer in self.observers {
            builder = builder.observer(observer);
        }
        Ok(Organism {
            soma: Arc::new(builder.build()?),
            ingress,
            voice_state,
            started: AtomicBool::new(false),
        })
    }
}

#[cfg(test)]
#[path = "assembler_tests.rs"]
mod tests;
