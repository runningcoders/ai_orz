//! Agent 思考生命周期协议
//!
//! 把「组织一次 Agent 思考」的过程收敛成可替换的协议：
//!
//! - [`LifecycleTurn`]：一次生命周期的通用上下文对象，收敛 `ctx / agent / scene /
//!   run_id / options / message` 等每个场景都会用到的参数；
//! - [`AgentLifecycle`] 声明 `prepare / execute / finish / on_error` 四个钩子；
//! - [`TurnRunner`] 是模板方法，负责调用顺序、失败钩子与「收尾恰好一次」；
//! - 场景实现只关心自己的装配与思考方式，不再各自复制收尾逻辑。
//!
//! 当前默认实现（覆盖全部顶层思考入口）：
//! - [`standard::StandardLifecycle`]：常规唤醒（`RuntimeAwakening::awaken`）；
//! - [`settle::SettleLifecycle`]：沉睡沉淀（`RuntimeAwakening::settle_pending`）；
//! - [`intent::IntentLifecycle`]：意图识别（`RuntimeAwakening::analyze_input_intent`）；
//! - [`reflex::ReflexLifecycle`]：反射旁路（Reflex 场景的一次唤醒）。
//!
//! ⚠️ 思考图（`legacy_awaken` / `legacy_settle`）与轮级思考循环
//! （`run_think_loop`）已退化为**底层执行基建**：它们只负责「怎么跑完一次思考」，
//! 而生命周期负责「一次思考由谁装配、什么时候开始、失败怎么收尾」。`Summary /
//! Compact` 是 awaken 内部阶段，不是独立入口，因此不单独建生命周期。

use async_trait::async_trait;
use std::time::Instant;

use crate::models::agent::Agent;
use crate::models::message::Message;
use crate::pkg::RequestContext;
use crate::service::domain::runtime::types::ThinkingOptions;
use common::enums::ThinkingScene;
use common::error::{Error, Result, err};

pub(crate) mod intent;
mod ports;
pub(crate) mod reflex;
pub(crate) mod settle;
pub(crate) mod standard;

pub(crate) use ports::LifecycleRuntime;

/// 生命周期规格：稳定标识 + 场景 + 能力声明
///
/// 能力声明供外部 Agent / 组合器做路由与前置判断，**不参与执行**。
/// 新增能力时只加字段，不改钩子签名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LifecycleSpec {
    /// 稳定标识（日志 / 轨迹 / 观测）
    pub name: &'static str,
    /// 对应思考场景
    pub scene: ThinkingScene,
    /// 思考期间是否支持增量注入（收件箱）
    pub streaming_inbox: bool,
    /// 是否包含压缩回环保底
    pub context_compaction: bool,
    /// 是否允许产出 / 注册产物
    pub artifact_emission: bool,
}

/// 一次生命周期的通用上下文
///
/// 所有场景共性参数都收在这里，钩子不再逐个接收；场景专属参数仍由实现自行持有，
/// 避免协议被某个具体场景撑爆。
pub(crate) struct LifecycleTurn {
    /// 请求上下文（`prepare` 中可被 enrich / 装配 Brain 改写）
    pub ctx: RequestContext,
    /// 本次执行使用的 Agent（`prepare` 中可装载 / 改写）
    pub agent: Option<Agent>,
    /// 思考场景
    pub scene: ThinkingScene,
    /// 本次生命周期的轨迹 run_id（各场景在 prepare 中补齐）
    pub run_id: String,
    /// 场景选项（项目 / 任务 / 用户画像 / 轮次上限）
    pub options: ThinkingOptions,
    /// 当前消息（沉淀场景为空；反射场景是合成的指导消息）
    pub message: Option<Message>,
    /// 回合开始时间（收尾统计耗时）
    pub started_at: Instant,
}

impl LifecycleTurn {
    pub(crate) fn new(ctx: RequestContext, scene: ThinkingScene) -> Self {
        Self {
            ctx,
            agent: None,
            scene,
            run_id: String::new(),
            options: ThinkingOptions::for_scene(scene),
            message: None,
            started_at: Instant::now(),
        }
    }

    pub(crate) fn with_agent(mut self, agent: Agent) -> Self {
        self.agent = Some(agent);
        self
    }

    pub(crate) fn with_options(mut self, options: ThinkingOptions) -> Self {
        self.options = options;
        self
    }

    pub(crate) fn with_message(mut self, message: Message) -> Self {
        self.message = Some(message);
        self
    }

    pub(crate) fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = run_id.into();
        self
    }

    pub(crate) fn set_agent(&mut self, agent: Agent) {
        self.agent = Some(agent);
    }

    pub(crate) fn set_message(&mut self, message: Message) {
        self.message = Some(message);
    }

    /// 取本轮 Agent；未准备时返回内部错误（由 runner 转成失败收尾）
    pub(crate) fn agent(&self) -> Result<&Agent> {
        self.agent
            .as_ref()
            .ok_or_else(|| err!(Internal, "lifecycle: agent 未准备"))
    }

    /// 取本轮消息；场景未提供消息时返回内部错误
    pub(crate) fn message(&self) -> Result<&Message> {
        self.message
            .as_ref()
            .ok_or_else(|| err!(Internal, "lifecycle: message 未准备"))
    }

    /// 已耗时（毫秒）
    pub(crate) fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }
}

/// 一次 Agent 思考的生命周期
///
/// # 约定
/// - `prepare` 可以改写 `turn.ctx` / `turn.agent`（例如装配 Brain 后补充模型字段）；
/// - `execute` 负责真正的思考，产出由实现自行保存，结束后由调用方读取；
/// - `finish` 无论成功失败都会**恰好调用一次**，实现必须能安全处理半初始化状态；
/// - `on_error` 在失败且 `finish` 之前调用，默认只记录告警。
#[async_trait]
pub(crate) trait AgentLifecycle: Send + Sync {
    /// 生命周期规格（名称 / 场景 / 能力）
    fn spec(&self) -> LifecycleSpec;

    /// 准备：装载、装配、初始化；允许改写 `turn` 中的通用上下文
    async fn prepare(&mut self, turn: &mut LifecycleTurn) -> Result<()>;

    /// 执行：跑思考循环 / 图编排
    async fn execute(&mut self, turn: &mut LifecycleTurn) -> Result<()>;

    /// 收尾：成功与失败都会调用且只调用一次
    ///
    /// `failure = Some` 表示本次生命周期以失败结束，实现据此做补偿或只释放资源。
    async fn finish(&mut self, turn: &LifecycleTurn, failure: Option<&Error>) -> Result<()> {
        let _ = (turn, failure);
        Ok(())
    }

    /// 失败钩子：`prepare` / `execute` 失败后、`finish` 前调用
    async fn on_error(&mut self, turn: &LifecycleTurn, error: &Error) {
        crate::log_warn!(
            &turn.ctx,
            "agent_lifecycle",
            "生命周期 {} 执行失败: {}",
            self.spec().name,
            error
        );
    }
}

/// 生命周期模板 runner
///
/// 只做一件事：按 `prepare → execute →（失败 on_error）→ finish` 的固定顺序驱动，
/// 保证收尾恰好一次。实现方因此不需要各自维护「失败也要清理」的分支。
pub(crate) struct TurnRunner<'a> {
    lifecycle: &'a mut dyn AgentLifecycle,
    turn: LifecycleTurn,
}

impl<'a> TurnRunner<'a> {
    pub(crate) fn new(lifecycle: &'a mut dyn AgentLifecycle, turn: LifecycleTurn) -> Self {
        Self { lifecycle, turn }
    }

    /// 驱动一次完整生命周期
    pub(crate) async fn run(self) -> Result<()> {
        let TurnRunner {
            lifecycle,
            mut turn,
        } = self;
        let spec = lifecycle.spec();
        crate::log_info!(
            &turn.ctx,
            "agent_lifecycle",
            "启动: name={}, scene={:?}",
            spec.name,
            turn.scene
        );

        // 1. 准备：失败也要走失败钩子 + 收尾（半初始化状态由实现自行兜底）
        if let Err(error) = lifecycle.prepare(&mut turn).await {
            lifecycle.on_error(&turn, &error).await;
            log_finish(
                lifecycle.finish(&turn, Some(&error)).await,
                &turn.ctx,
                spec.name,
            );
            crate::log_error!(
                &turn.ctx,
                "agent_lifecycle",
                "准备失败: name={}, error={}",
                spec.name,
                error
            );
            return Err(error);
        }

        // 2. 执行：正常结束走 finish(None)，失败走 on_error + finish(Some)
        match lifecycle.execute(&mut turn).await {
            Ok(()) => {
                log_finish(lifecycle.finish(&turn, None).await, &turn.ctx, spec.name);
                crate::log_info!(
                    &turn.ctx,
                    "agent_lifecycle",
                    "完成: name={}, elapsed_ms={}",
                    spec.name,
                    turn.elapsed_ms()
                );
                Ok(())
            }
            Err(error) => {
                lifecycle.on_error(&turn, &error).await;
                log_finish(
                    lifecycle.finish(&turn, Some(&error)).await,
                    &turn.ctx,
                    spec.name,
                );
                crate::log_error!(
                    &turn.ctx,
                    "agent_lifecycle",
                    "执行失败: name={}, error={}",
                    spec.name,
                    error
                );
                Err(error)
            }
        }
    }
}

/// 收尾失败只告警：它不能覆盖本次生命周期的真实结果。
fn log_finish(result: Result<()>, ctx: &RequestContext, name: &str) {
    if let Err(e) = result {
        crate::log_warn!(
            ctx,
            "agent_lifecycle",
            "收尾失败: name={}, error={}",
            name,
            e
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FailAt {
        None,
        Prepare,
        Execute,
    }

    struct RecordingLifecycle {
        fail_at: FailAt,
        events: Arc<Mutex<Vec<&'static str>>>,
        finish_count: Arc<Mutex<usize>>,
    }

    /// `RecordingLifecycle::new` 的完整返回值：被测对象 + 两个共享句柄
    /// （事件序列 / 收尾次数）。
    type RecordingFixture = (
        RecordingLifecycle,
        Arc<Mutex<Vec<&'static str>>>,
        Arc<Mutex<usize>>,
    );

    impl RecordingLifecycle {
        fn new(fail_at: FailAt) -> RecordingFixture {
            let events = Arc::new(Mutex::new(Vec::new()));
            let finish_count = Arc::new(Mutex::new(0));
            (
                Self {
                    fail_at,
                    events: Arc::clone(&events),
                    finish_count: Arc::clone(&finish_count),
                },
                events,
                finish_count,
            )
        }
    }

    #[async_trait]
    impl AgentLifecycle for RecordingLifecycle {
        fn spec(&self) -> LifecycleSpec {
            LifecycleSpec {
                name: "recording",
                scene: ThinkingScene::Awaken,
                streaming_inbox: false,
                context_compaction: false,
                artifact_emission: false,
            }
        }

        async fn prepare(&mut self, _turn: &mut LifecycleTurn) -> Result<()> {
            self.events.lock().unwrap().push("prepare");
            if self.fail_at == FailAt::Prepare {
                return Err(common::error::err!(Internal, "prepare failed"));
            }
            Ok(())
        }

        async fn execute(&mut self, _turn: &mut LifecycleTurn) -> Result<()> {
            self.events.lock().unwrap().push("execute");
            if self.fail_at == FailAt::Execute {
                return Err(common::error::err!(Internal, "execute failed"));
            }
            Ok(())
        }

        async fn finish(&mut self, _turn: &LifecycleTurn, failure: Option<&Error>) -> Result<()> {
            self.events.lock().unwrap().push(if failure.is_some() {
                "finish:error"
            } else {
                "finish:ok"
            });
            *self.finish_count.lock().unwrap() += 1;
            Ok(())
        }

        async fn on_error(&mut self, _turn: &LifecycleTurn, _error: &Error) {
            self.events.lock().unwrap().push("on_error");
        }
    }

    async fn test_turn() -> LifecycleTurn {
        crate::pkg::storage::test_support::init_for_test().await;
        LifecycleTurn::new(RequestContext::builder().build(), ThinkingScene::Awaken)
    }

    /// 正常路径：prepare → execute → finish(Ok)，收尾恰好一次
    #[tokio::test]
    async fn runner_happy_path_orders_hooks() {
        let (mut lifecycle, events, finish_count) = RecordingLifecycle::new(FailAt::None);
        TurnRunner::new(&mut lifecycle, test_turn().await)
            .run()
            .await
            .expect("happy path should succeed");

        assert_eq!(
            *events.lock().unwrap(),
            vec!["prepare", "execute", "finish:ok"]
        );
        assert_eq!(*finish_count.lock().unwrap(), 1);
    }

    /// 执行失败：仍先走 on_error，再以 failure=Some 收尾恰好一次
    #[tokio::test]
    async fn runner_execute_failure_calls_on_error_then_finish() {
        let (mut lifecycle, events, finish_count) = RecordingLifecycle::new(FailAt::Execute);
        let result = TurnRunner::new(&mut lifecycle, test_turn().await)
            .run()
            .await;

        assert!(result.is_err(), "执行失败应向上返回错误");
        assert_eq!(
            *events.lock().unwrap(),
            vec!["prepare", "execute", "on_error", "finish:error"]
        );
        assert_eq!(*finish_count.lock().unwrap(), 1);
    }

    /// 准备失败：不进入 execute，失败钩子与收尾仍然执行
    #[tokio::test]
    async fn runner_prepare_failure_skips_execute_but_finishes() {
        let (mut lifecycle, events, finish_count) = RecordingLifecycle::new(FailAt::Prepare);
        let result = TurnRunner::new(&mut lifecycle, test_turn().await)
            .run()
            .await;

        assert!(result.is_err(), "准备失败应向上返回错误");
        assert_eq!(
            *events.lock().unwrap(),
            vec!["prepare", "on_error", "finish:error"]
        );
        assert_eq!(*finish_count.lock().unwrap(), 1);
    }
}
