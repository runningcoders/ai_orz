//! 语音打断接线：**内容面走消息、控制面走直连**（零框架改动）
//!
//! # 两条通道，两条路，互不等待（设计 §四 · 双通道分离）
//!
//! ```text
//! 内容面（转写正文）  deliver_transcript()
//!   └─ message domain → messages 表（唯一事实源）
//!        └─ 既有 dal::message::try_deliver_to_reflex（本模块一行不碰）
//!             └─ GuidanceItem{message_id, inline: None} → reflex.input
//!
//! 控制面（barge_in / vad_*）  handle_control_frame()
//!   ├─ BargeIn            → abort 在飞的 synthesize 任务（客户端放弃请求即取消）
//!   └─ VadStart / VadEnd  → 计数 / 留痕
//!   ※ 到此为止：不构造 SensorSignal、不 publish、不进 route_signal、不调 decide
//! ```
//!
//! # 为什么控制面**绝不**进 reflex 链路
//!
//! reflex 是「刺激 → 分流 → 决策」的通道，而 `barge_in` 是一个**已经判完的指令**
//! ——VAD 在浏览器侧已经判定了「用户在说话」，它不需要再被谁判一次。更要紧的是
//! 实测语义：`route_signal()` 把未知 `source` 一律判给 `Ruleset`，而 `Ruleset` 的
//! 唯一消费者是 `decision_hook.decide`（`host.rs` 的 Ruleset 分支）。把 barge_in 塞进
//! `SensorSignal{source:"audio"}` ⇒ 它会被当实时刺激送进 decide 脚本，直接撞红线 1
//! （ASR/TTS 绝不进决定沙箱）。
//!
//! 因此本模块在自己的入口处就分流：控制帧**到此为止**，不经过任何 reflex 设施。
//! 收益是可核验的：`route.rs` / `host.rs` / `lifecycle/` / `reflex/{bridge,session,stream}.rs`
//! **全部 0 行改动**（W6）。
//!
//! # 取消语义的诚实边界（W3②）
//!
//! `TtsDao::synthesize` 是 **HTTP 请求-响应一次性聚合**（组一个请求 → 发送 →
//! 解码全部块），`AudioTransport` 没有连接句柄。所以本层唯一合法的取消语义是
//! **abort 在飞的 future**：客户端放弃请求就是取消。
//!
//! 它保证的是「**交付侧不再交付**」——future 被 drop、结果不再产生；
//! **不保证**对端连接被关闭（HTTP/1.1 没有语义化取消通道）。因此本模块与测试
//! 一律表述为「已停止向播放侧交付」；对端是否停止合成**不在断言范围内**，也不
//! 作为成果宣称。将来接 WS 真流式 TTS 时 cancel 必须改成真帧
//! （`finish-task` + `directive=cancel`），登记为 `[联调待补-5]`。
//!
//! # 本模块**不做**什么
//!
//! - 不写 `ReflexSessionClose::Interrupted`（`INTERRUPTED_PREFIX` 是**会话异常终止**的
//!   trace 前缀，`bridge.rs` 常量；用户正常打断写它会污染 trace 语义，W5 钉死）；
//! - 不构造 `SensorSignal`、不新增任何构造点（W8②）；
//! - 不做播放 / 队列 / 回声判定（V3 前端）；不改 adapter/audio 内部（V2）；
//! - 不加 DB 字段、不加 migration。

use crate::pkg::RequestContext;
use crate::pkg::adapter::audio_control::AudioControlFrame;
use crate::service::dao::audio::TtsDao;
use crate::service::domain::message::SendToAgentCommand;
use common::enums::{MessageRole, MessageType};
use common::error::Result;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::task::JoinHandle;

/// 一次转写落库的参数（「这条转写属于谁、在哪个上下文里」）
///
/// 收成结构体而不是七个位置参数：它们是**同一件事的字段**（一条语音消息的定位
/// 与来源），逐字段位置传参迟早出现两个 `Option<&str>` 相邻而传反。
#[derive(Debug, Clone, Copy)]
pub struct TranscriptDelivery<'a> {
    /// 转写正文（ASR 稳定转写结果）
    pub text: &'a str,
    /// 收件 Agent（这条语音消息说给谁）
    pub to_agent_id: &'a str,
    /// 发送者 ID（真实说话人：用户 ID 或 Agent ID）
    pub from_id: &'a str,
    /// 发送者角色（与 `from_id` 一致，由入口层保证）
    pub from_role: MessageRole,
    /// 关联项目（可选）
    pub project_id: Option<&'a str>,
    /// 关联任务（可选）
    pub task_id: Option<&'a str>,
}

/// 控制帧的处置结果（**可观测的三种，无第四种**）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlDisposition {
    /// 未开启语音会话 / 没有在飞请求：帧被忽略（W7 的判据载体之一）
    Ignored,
    /// 真的停住了在飞合成（abort 成功，取消计数 +1）
    Cancelled,
    /// 仅计数留痕（vad_start / vad_end）
    Counted,
}

/// 一次控制帧分发的产出
///
/// `cancelled` 把被 abort 的任务句柄交出去，只为**可证伪**：W3② 要断言
/// 「句柄确实被 abort 且 `is_cancelled()` 为真」。生产侧直接丢弃即可（丢弃不会
/// 影响已 abort 的任务）。
#[derive(Debug)]
pub struct ControlOutcome {
    /// 本次处理的帧
    pub frame: AudioControlFrame,
    /// 处置结果
    pub disposition: ControlDisposition,
    /// barge_in 且确有在飞请求时，被 abort 的合成任务句柄
    pub cancelled: Option<JoinHandle<()>>,
}

impl ControlOutcome {
    fn ignored(frame: AudioControlFrame) -> Self {
        Self {
            frame,
            disposition: ControlDisposition::Ignored,
            cancelled: None,
        }
    }

    fn counted(frame: AudioControlFrame) -> Self {
        Self {
            frame,
            disposition: ControlDisposition::Counted,
            cancelled: None,
        }
    }
}

/// 在飞的合成任务（持有 `JoinHandle` 即持有取消能力）
///
/// 为什么必须持句柄：`TtsDao::synthesize` 是聚合式调用，除了 abort 它的
/// future 之外没有任何「让它在半路停下」的接口——这正是「客户端放弃请求」在
/// 客户端侧的唯一表达方式。
#[derive(Debug)]
pub struct AudioPlayback {
    /// `Some` = 任务仍在飞；`cancel()` 后为 `None`（一个任务只能取消一次）
    handle: Option<JoinHandle<()>>,
}

impl AudioPlayback {
    /// 该合成任务是否仍在飞
    pub fn is_running(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// 取消：abort 并交出句柄（**每个任务只能取消一次**，重复调用返回 `None`）
    ///
    /// # 为什么已完成的句柄返回 `None`
    ///
    /// `JoinHandle::abort()` 对**已完成**的 future 是 no-op（tokio 语义）。若这里
    /// 无条件交出句柄，调用侧就会为一次「什么都没停住」的 barge_in 递增取消计数
    /// ——那个计数于是退化成「收到几次 barge_in」，未来有人拿它当打断指标必然误读。
    /// 所以先判 `is_finished()`：已完成 ⇒ 清空槽位、返回 `None`、不计数。
    ///
    /// 计数口径因此精确定义为：**abort 被打在一个尚未完成的句柄上**。
    /// 极窄竞态（判完 `is_finished()` 后任务恰好自行结束）无法消除也不影响判据：
    /// 那一瞬任务确实尚未完成，abort 的语义正确。
    ///
    /// 返回句柄而不是 `bool`：调用方（含测试）要能对同一个 handle 断言
    /// 「await 得 `Err` 且 `is_cancelled()`」，只回报 `bool` 就无法证明
    /// 「abort 打在了正确的 handle 上」。
    pub fn cancel(&mut self) -> Option<JoinHandle<()>> {
        let handle = self.handle.take()?;
        if handle.is_finished() {
            return None;
        }
        handle.abort();
        Some(handle)
    }
}

/// 语音打断接线器（L2 内容面 + L0 控制面）
///
/// 一个 Agent 一个实例（由装配方持有）；本模块**不注册全局单例**——它不需要
/// 跨进程可见性，也就不引入静态状态。
///
/// 手写 `Debug` 而不是 derive：`Arc<dyn TtsDao>` 无 `Debug` 约束，
/// 为它加超 trait 会污染 DAO 的 trait 定义。
pub struct ReflexAudioBridge {
    /// 嘴巴 DAO（本模块只调 `synthesize`，类型上就拿不到 ASR 能力）
    gateway: Arc<dyn TtsDao>,
    /// 当前在飞合成（同一时刻只允许一段机器说话，新的合成顶替旧的）
    playback: Mutex<Option<AudioPlayback>>,
    /// 语音会话开关：未开启时控制帧与转写**都不产生副作用**（W7 的判据载体）
    enabled: AtomicBool,
    /// 真的停住在飞合成的次数（**只在 abort 成功时 +1**，W3① 的断言对象）
    cancels: AtomicUsize,
    /// VAD 语音起点计数
    vad_starts: AtomicUsize,
    /// VAD 语音终点计数
    vad_ends: AtomicUsize,
}

impl std::fmt::Debug for ReflexAudioBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReflexAudioBridge")
            .field("enabled", &self.is_enabled())
            .field("cancels", &self.cancels())
            .field("vad_starts", &self.vad_starts())
            .field("vad_ends", &self.vad_ends())
            .finish_non_exhaustive()
    }
}

impl ReflexAudioBridge {
    /// 构造：语音会话**默认关闭**（未显式开启前一切副作用都不发生）
    pub fn new(gateway: Arc<dyn TtsDao>) -> Self {
        Self {
            gateway,
            playback: Mutex::new(None),
            enabled: AtomicBool::new(false),
            cancels: AtomicUsize::new(0),
            vad_starts: AtomicUsize::new(0),
            vad_ends: AtomicUsize::new(0),
        }
    }

    /// 开启 / 关闭语音会话
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// 语音会话是否开启
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// 已停住在飞合成的次数（W3① 断言 `== 1`）
    pub fn cancels(&self) -> usize {
        self.cancels.load(Ordering::SeqCst)
    }

    /// VAD 起点计数
    pub fn vad_starts(&self) -> usize {
        self.vad_starts.load(Ordering::SeqCst)
    }

    /// VAD 终点计数
    pub fn vad_ends(&self) -> usize {
        self.vad_ends.load(Ordering::SeqCst)
    }

    /// 是否有一段机器说话正在进行（用于装配方判断要不要接新转写）
    pub fn is_speaking(&self) -> bool {
        let guard = self.playback.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(AudioPlayback::is_running)
    }

    /// 发起一次合成（**不 await**：把任务交出去，控制面才有东西可打断）
    ///
    /// 返回 `false` 表示语音会话未开启或文本为空（不发起、不产生任何任务）。
    ///
    /// `ctx` 随任务一起交出：合成失败/计量的留痕发生在 DAO 内（`model_call` 的
    /// `tts` 桶 + 失败日志），没有上下文就只能记一条无主事件。
    ///
    /// 结果在此丢弃：本单不做播放（V3 前端负责），而合成结果一旦被丢弃，
    /// 「中断后不再产出新块」就由 future 的 drop 在结构上保证（W3②）。
    pub fn speak(&self, ctx: RequestContext, text: impl Into<String>) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let text = text.into();
        if text.trim().is_empty() {
            return false;
        }
        let gateway = Arc::clone(&self.gateway);
        let handle = tokio::spawn(async move {
            // 取消发生时这个 future 被 drop：`synthesize` 内部所有未完成的
            // await（含 `AudioTransport::send`）一并 drop，后续不再产出任何块。
            //
            // 错误在交付侧无意义：被 abort 的合成必然被丢弃，真正需要上报的失败
            // 由装配方在自己的调用点决定（本模块不持有日志/上报通道）。
            let _ = gateway.synthesize(ctx, &text).await;
        });
        let mut guard = self.playback.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(AudioPlayback {
            handle: Some(handle),
        });
        true
    }

    /// 处理一条入站控制帧（**控制面终点**）
    ///
    /// - 未开启语音会话 → [`ControlDisposition::Ignored`]，无任何副作用（W7）
    /// - `BargeIn` → abort 在飞合成；**只有真的停住了才 +1**（W3①）
    /// - `VadStart` / `VadEnd` → 计数（不取消、不碰会话状态）
    ///
    /// ⚠️ 本函数**同步**且不 async：控制面不需要 await 任何东西——abort 是同步的，
    /// 计数是原子的。「控制是直连」在这个签名上就是字面意义。
    pub fn handle_control_frame(&self, frame: AudioControlFrame) -> ControlOutcome {
        if !self.is_enabled() {
            return ControlOutcome::ignored(frame);
        }
        match frame {
            AudioControlFrame::BargeIn => {
                let cancelled = {
                    let mut guard = self.playback.lock().unwrap_or_else(|e| e.into_inner());
                    guard.as_mut().and_then(AudioPlayback::cancel)
                };
                // 与 `requires_cancel()` 同源：新增帧类型时编译器会强制回答
                // 「它要不要取消」，这里不会静默漏掉。
                debug_assert!(frame.requires_cancel());
                let Some(handle) = cancelled else {
                    // 没有在飞请求（机器没在说话）：不计数——「取消 0 次」是事实，
                    // 把它记成 1 会让 W3① 的 `== 1` 失去意义。
                    return ControlOutcome::ignored(frame);
                };
                self.cancels.fetch_add(1, Ordering::SeqCst);
                ControlOutcome {
                    frame,
                    disposition: ControlDisposition::Cancelled,
                    cancelled: Some(handle),
                }
            }
            AudioControlFrame::VadStart => {
                self.vad_starts.fetch_add(1, Ordering::SeqCst);
                ControlOutcome::counted(frame)
            }
            AudioControlFrame::VadEnd => {
                self.vad_ends.fetch_add(1, Ordering::SeqCst);
                ControlOutcome::counted(frame)
            }
        }
    }

    /// 内容面：把一次稳定转写**落成消息**（正文是唯一事实源）
    ///
    /// 返回 `Some(message_id)` = 已落库；`None` = 未开启语音会话或空白转写
    /// （两种情况都不落库、不投递，W7 的「转写投递路径不触发」）。
    ///
    /// 落库之后**不需要本模块做任何投递动作**：`dal::message::try_deliver_to_reflex`
    /// 会在写路径上按「Agent 处于 Reflex 模式 + 绑定上下文命中」把
    /// `GuidanceItem{message_id, inline: None}` 直投 `reflex.input`。
    /// 这正是「零框架改动」的落点：既有链路对新来源自动成立（W2/W6）。
    pub async fn deliver_transcript(
        &self,
        ctx: crate::pkg::RequestContext,
        delivery: TranscriptDelivery<'_>,
    ) -> Result<Option<String>> {
        if !self.is_enabled() {
            return Ok(None);
        }
        let text = delivery.text.trim();
        if text.is_empty() {
            // 空转写不落库：一条空消息会唤醒一次大脑，消耗一次完整的思考成本。
            return Ok(None);
        }
        // 先绑定 Arc 再取 delivery：直接链式调用会让临时 Arc 在 await 前被 drop。
        let message_domain = crate::service::domain::message::domain();
        let message = message_domain
            .delivery()
            .send_to_agent(
                ctx,
                SendToAgentCommand {
                    from_id: delivery.from_id,
                    from_role: delivery.from_role,
                    to_agent_id: delivery.to_agent_id,
                    content: text,
                    project_id: delivery.project_id,
                    task_id: delivery.task_id,
                    reply_to_id: None,
                    external: Default::default(),
                    attachment_ids: None,
                    message_type: MessageType::Text,
                },
            )
            .await?;
        Ok(Some(message.id().to_string()))
    }
}
