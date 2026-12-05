//! 反射旁路大脑：一次 `ThinkingScene::Reflex` 场景的唤醒
//!
//! 与 `awakening` / `legacy_settle` / `intent_analyze` 平级的一组 domain 实现。
//! 本文件只保留入口与输入值对象；真正的场景编排已收敛到
//! [`lifecycle::reflex::ReflexLifecycle`](super::lifecycle::reflex::ReflexLifecycle)，
//! 由 [`TurnRunner`](super::lifecycle::TurnRunner) 统一驱动
//! `prepare → execute → finish`，与常规唤醒共用同一套生命周期协议。
//!
//! ⚠️ 产物是**编译产物**（索引 + 三份文件）：索引给 game_id / skills 与 build 号，
//! 三份文件是 manual.md（战术理念）/ game_manual.md（操作全集）/ ruleset.json（规则树）。
//! 产物正文**不进 Prompt**——只注入编号 + 相对路径，大脑需要时自己 `fs_read`；改产物
//! 即 `fs_write` 覆盖（贴补丁），写完下一帧快通道直接加载。快判侧由 `reflex_decision.rs`
//! 优先读产物内联树，无树才回退技能三表。一个 Agent 同一时刻只服务一款游戏。
//!
//! ⚠️ 思考过程中大脑可用 ontology 工具读图谱 / 读本体提升认知、校验动作合法性；
//! 退出复盘时写回技能（self_evolution）与知识图谱（ontology 写工具）。
//!
//! ⚠️ 流式追加：连发的多条指导不各起一个思考，而是进同一 `GuidanceStream` 锚点，
//! 由单 worker 跑一次思考图、每轮 LLM 前 drain 注入（见 `run_think`）；不查 messages
//! 表——信号已经过 reflex session 规划。宿主 `enqueue_guidance` 负责单飞与接力，
//! 退出状态不打断已启动的思考，复盘消息也走同一锚点。
//!
//! 入口：`RuntimeAwakening::run_reflex_guidance` → `run_reflex_guidance_impl`。

use std::sync::Arc;

use crate::models::prompt_builder::ReflexPromptScene;
use crate::pkg::RequestContext;
use crate::pkg::reflex::frame_buffer::ReflexKeyFrameBuffer;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::lifecycle;
use crate::service::domain::runtime::lifecycle::reflex::ReflexLifecycle;
use common::enums::ThinkingScene;
use common::error::Result;

/// 指导正文送入 Prompt 前的长度上限（防止一条巨消息撑爆旁路上下文）。
const MAX_GUIDANCE_CHARS: usize = 4000;

/// 一次旁路思考的输入包：正文 + 任务上下文 + 场景词 + 增量收件箱。
/// 收成值对象避免 `run_reflex_guidance_impl` 参数超过 clippy 上限。
pub(crate) struct ReflexGuidanceInput<'a> {
    pub guidance: &'a str,
    pub project_id: &'a str,
    pub task_id: &'a str,
    pub inbox: Option<&'a super::reflex_inbox::ReflexInbox>,
    pub scene: ReflexPromptScene,
    /// 本次旁路思考的轨迹 run_id。
    ///
    /// ⚠️ 必须每次唯一：轨迹查询按 `(agent_id, run_id, scene)` 合并，用常量会把
    /// 同一个 Agent 的历次指导并成一条 run，轮次无限累加。
    pub run_id: &'a str,
    /// 快通道会话内关键帧（上限 64，含当时决策）：大脑判定拼「历史关键帧」区块用。
    pub key_frames: Option<Arc<ReflexKeyFrameBuffer>>,
    /// 当帧视觉输入（游戏画面等）：作为多模态 part 注入当前消息。
    pub images: &'a [crate::models::cortex_types::ImagePart],
}

impl RuntimeDomainImpl {
    /// 跑一次 Reflex 场景的思考生命周期。
    ///
    /// 产物文件由 Agent 经 FS 工具写到固定锚点、经产物工具注册为任务产物；
    /// 框架不手写产物，也不从 Final 兜底写入。
    pub(crate) async fn run_reflex_guidance_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        input: ReflexGuidanceInput<'_>,
    ) -> Result<()> {
        let ReflexGuidanceInput {
            guidance,
            project_id,
            task_id,
            inbox,
            scene,
            run_id,
            key_frames,
            images,
        } = input;
        let guidance: String = guidance.chars().take(MAX_GUIDANCE_CHARS).collect();
        if guidance.trim().is_empty() {
            return Ok(());
        }

        // 借用视角 → 生命周期需要的所有权；之后由 runner 统一驱动。
        let turn = lifecycle::LifecycleTurn::new(ctx, ThinkingScene::Reflex)
            .with_run_id(run_id.to_string());
        let mut lifecycle = ReflexLifecycle::new(
            Arc::new(self.clone()),
            agent_id.to_string(),
            guidance,
            project_id.to_string(),
            task_id.to_string(),
            inbox.cloned(),
            scene,
            key_frames,
            images.to_vec(),
        );
        lifecycle::TurnRunner::new(&mut lifecycle, turn).run().await
    }
}
