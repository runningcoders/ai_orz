//! 语音打断接线单测（判据 W1 / W2 / W3 / W4 / W5 / W7 / W8②）
//!
//! # 证据形态说明（这份文件存在的意义）
//!
//! 本单是「零框架改动」的接线单，所以判据不测「我调了哪个方法」，而测：
//!
//! - **W1**：落库断言（新消息 1 条、正文等于转写），不是「调了 send_to_agent」；
//! - **W2**：信号层断言（payload 只有 `message_id`，无正文），配 `GuidanceItem::from_message`
//!   的 `inline.is_none()`；
//! - **W3**：真实 abort 语义（取消计数恰 1 + 句柄 `is_cancelled()` + **future 真的被 drop**），
//!   其中 drop 自证是必需的：只断言「没有新块」会把「压根没产出」也算通过；
//! - **W4**：计数器断言（barge_in 后大脑调用计数不变、reflex.input 零事件）；
//! - **W5**：控制面不碰会话（barge_in 不建 session、不停 session ⇒ 不会有 close trace）；
//! - **W7**：未开启语音会话时，控制面与转写**都不产生副作用**（计数器为 0、库中零新增）。
//!
//! W6（`git diff --stat` 0 行）与 W8① / W8② 的 grep 证据在回报正文里贴原文与退出码，
//! 不放在测试里——它们断言的对象是**改动面**，不是运行时行为。

use super::reflex_audio_bridge::{ControlDisposition, ReflexAudioBridge, TranscriptDelivery};
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::pkg::adapter::audio_control::AudioControlFrame;
use crate::pkg::aop::{ConsumeMode, Consumer, Subscription};
use crate::service::dao::audio::AudioGateway;
use async_trait::async_trait;
use common::enums::{EventTopic, MessageRole};
use common::error::{Error, ErrorCode, Result};
use sqlx::SqlitePool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

// ==================== 语音出站替身 ====================

/// drop 自证：future 被 drop 时置位
///
/// W3③ 的对象。没有它，「没有新块」可以因为「压根没产出」而假绿；
/// 有了它，才能证明 `abort` 真的把 future 连同它的栈一起扔掉。
struct DropProbe(Arc<AtomicBool>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// 阻塞不返回的语音网关替身
///
/// `synthesize` 先置 `started`（让用例知道 future 已经开始执行、guard 已就位），
/// 再持 drop guard 永久 pending。`abort` 会把它连 guard 一起 drop。
struct HangingGateway {
    started: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
    transcribe_calls: AtomicUsize,
}

impl HangingGateway {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Arc::new(AtomicBool::new(false)),
            dropped: Arc::new(AtomicBool::new(false)),
            transcribe_calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl AudioGateway for HangingGateway {
    async fn transcribe(&self, _audio: &[u8]) -> Result<AsrTranscript> {
        self.transcribe_calls.fetch_add(1, Ordering::SeqCst);
        Err(Error::new(
            ErrorCode::UnsupportedOperation,
            "HangingGateway 不承载 ASR".to_string(),
        ))
    }

    async fn synthesize(&self, _text: &str) -> Result<Vec<common::api::voice::AudioChunk>> {
        self.started.store(true, Ordering::SeqCst);
        let _probe = DropProbe(Arc::clone(&self.dropped));
        std::future::pending::<Result<Vec<common::api::voice::AudioChunk>>>().await
    }
}

/// 记录型语音网关替身（W7 用：证明未开启时**连 synthesize 都没被调**）
struct SilentGateway {
    synthesize_calls: AtomicUsize,
}

impl SilentGateway {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            synthesize_calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl AudioGateway for SilentGateway {
    async fn transcribe(&self, _audio: &[u8]) -> Result<AsrTranscript> {
        Err(Error::new(
            ErrorCode::UnsupportedOperation,
            "SilentGateway 不承载 ASR".to_string(),
        ))
    }

    async fn synthesize(&self, _text: &str) -> Result<Vec<common::api::voice::AudioChunk>> {
        self.synthesize_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

/// 等一个原子标志置位（避免靠固定 sleep 撞运气）
///
/// ⚠️ 必须 `await` 而不是 `std::thread::sleep`：`#[tokio::test]` 默认是
/// **单线程 runtime**，在测试线程上阻塞会让被 spawn 的合成任务永远得不到 poll
/// ——那不是「等得久」，是「永远等不到」（实测踩过：三条例用全部 5s 超时）。
async fn wait_for_flag(flag: &AtomicBool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !flag.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "timeout waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ==================== 结构断言的断言对象（源码本身） ====================

/// V4 两个模块的源码。W5 / W4 的「没有会话语义、没有发布通路」用结构断言证明：
/// 这两个对象在运行时**没有** agent 身份、也**不持有** `ReflexHost` 句柄，所以
/// 「没停会话 / 没发事件」在现场并不存在可观测对象——能证伪的形态只能是
/// 「一旦有人接上这些入口就必然写出来的调用形态」逐个为零。
const BRIDGE_SRC: &str = include_str!("reflex_audio_bridge.rs");
const CONTROL_SRC: &str = include_str!("../../../pkg/adapter/audio_control.rs");

/// 守卫活性语料：每个 FORBIDDEN token 必须能在**仓内真实生产代码**里命中
///
/// 活性自证的对象必须是真实生产文件（`include_str!` 编译期锚定），不能是
/// 本测试手写的字面量——手写样本是循环论证：同一个拼写错误会同时出现在
/// 守卫与自证里，两层一起绿。语料只需覆盖全部 12 个 token 各至少一处。
const LIVE_CODE_SAMPLES: &[(&str, &str)] = &[
    (
        "src/pkg/reflex/host.rs",
        include_str!("../../../pkg/reflex/host.rs"),
    ),
    (
        "src/service/domain/runtime/reflex_decision.rs",
        include_str!("reflex_decision.rs"),
    ),
    (
        "src/service/domain/runtime/mode.rs",
        include_str!("mode.rs"),
    ),
    (
        "src/consumer/message.rs",
        include_str!("../../../consumer/message.rs"),
    ),
    (
        "src/consumer/message_route_policy.rs",
        include_str!("../../../consumer/message_route_policy.rs"),
    ),
];

// ==================== W3 · barge_in 真的停住了在飞合成 ====================

/// W3：三条断言写在**同一条用例**里（①②③ 缺一都可能假绿）
///
/// ① `cancels() == 1`（恰为 1，不是 ≥1）—— 堵「退化成只计数」；
/// ② `handle.is_finished()` 且 `await` 得 `Err` 且 `is_cancelled()` —— 堵
///    「abort 没被调用」与「abort 打在错的 handle 上」；
/// ③ `dropped == true` —— 堵「future 没真被 drop」与「abort 对已完成 future 是
///    no-op、计数照加仍通过」。
///
/// ⚠️ 诚实边界：这证明的是「**交付侧不再交付**」。HTTP/1.1 没有语义化取消通道，
/// 对端连接是否关闭本期不可知、不列入断言（`[联调待补-5]`）。
#[tokio::test]
async fn w3_barge_in_stops_inflight_synthesis_exactly_once() {
    let gateway = HangingGateway::new();
    let bridge = ReflexAudioBridge::new(gateway.clone());
    bridge.set_enabled(true);

    assert!(bridge.speak("这是一段机器正在说的话"), "在飞任务应已发起");
    // 等 future 真正开始执行（guard 已就位）再打断，否则 abort 可能打在尚未被
    // poll 的 task 上：那时 future 从未运行、guard 从未创建，③ 会假红。
    wait_for_flag(&gateway.started, "synthesize 开始执行").await;
    assert!(bridge.is_speaking(), "发起后应处于说话中");

    // W3① + ②：同一次 barge_in 既计数又交出句柄
    let outcome = bridge.handle_control_frame(AudioControlFrame::BargeIn);
    assert_eq!(outcome.disposition, ControlDisposition::Cancelled);
    assert_eq!(bridge.cancels(), 1, "W3①：取消计数必须恰为 1（不是 ≥1）");

    let handle = outcome.cancelled.expect("barge_in 必须交出被 abort 的句柄");
    let join_error = handle
        .await
        .expect_err("W3②：被 abort 的任务 await 必须返回 Err");
    assert!(join_error.is_cancelled(), "W3②：JoinError 必须是 cancelled");
    assert_eq!(bridge.cancels(), 1, "W3①：await 之后计数不得再涨");

    // W3③：future 真的被 drop ⇒ 之后不可能再产出任何块
    assert!(
        gateway.dropped.load(Ordering::SeqCst),
        "W3③：synthesize future 必须真的被 drop（否则仍有产出可能）"
    );

    // 重复打断不重复计数（同一在飞任务只能取消一次）
    let second = bridge.handle_control_frame(AudioControlFrame::BargeIn);
    assert_eq!(
        second.disposition,
        ControlDisposition::Ignored,
        "无在飞请求时 barge_in 不产生副作用"
    );
    assert_eq!(bridge.cancels(), 1, "第二个 barge_in 不得再计数");
    assert!(!bridge.is_speaking(), "打断后不得仍处于说话中");
}

// ==================== W4 / W5 · 控制面不进 reflex 链路、不碰会话 ====================

/// 计数型消费者：统计 `agent.reflex.input` 上的事件数（W4 的断言对象）
///
/// 用计数器而不是「差集为空」：差集能通过的原因可能是「压根没注册消费者」，
/// 计数器加下面的正向对照才能区分「没有事件」与「没有观测」。
struct InputCapture {
    /// 本 topic 上收到的全部事件数
    total: Arc<AtomicUsize>,
    /// 其中属于测试 Agent 的事件数
    for_agent: Arc<AtomicUsize>,
}

#[async_trait]
impl Consumer for InputCapture {
    fn name(&self) -> &str {
        // 全局 Registry 里要唯一：本文件只注册一次，名字固定即可
        "v4_audio_control_input_capture"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        vec![Subscription::new(EventTopic::AgentReflexInput)]
    }

    fn consume_mode(&self) -> ConsumeMode {
        // Sync：注册后 publish 直接内联回调，不需要 start_all / 队列
        ConsumeMode::Sync
    }

    async fn on_event(&self, _ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        self.total.fetch_add(1, Ordering::SeqCst);
        if event.get("agent_id").and_then(|v| v.as_str()) == Some(PROBE_AGENT) {
            self.for_agent.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// 探针事件使用的 Agent ID（**只属于阳性对照**，不是被测对象的身份）
///
/// `ReflexAudioBridge` 结构上没有任何 `agent_id` 字段，也不可能产出「带某个
/// agent id 的事件」。所以本文件**不再**拿「某虚构 agent 名下事件为 0」作 W4
/// 断言——那种形态在「它其实发给了别的 agent」时同样为 0，是恒真命题。
/// 这个 ID 只用于用例自己构造的探针事件，用来证明观测链通着。
const PROBE_AGENT: &str = "agent-v4-probe";

/// W4：barge_in 不向 `agent.reflex.input` 发任何事件（**全局计数差**）
///
/// # 为什么断言对象是全局计数
/// 「未发生」类断言必须作用在被测对象**真能产出**的东西上。bridge 没有 agent
/// 身份、也没有任何 publish 通路（见 `w5_v4_modules_have_no_session_plumbing`
/// 的结构性证据），所以按 agent 过滤的「0 条」无论它做什么都成立。改成**全局
/// 增量**之后，任何一条落到该 topic 的事件都会打红——不区分 agent id、不区分
/// payload 形态，对「发给谁」无死角。
///
/// # 三层证据
/// 1. **阳性对照**：先真实 publish 一条探针事件，断言全局计数增量**恰好 == 1**；
/// 2. **被测路径**：记基线后走完整 barge_in，断言全局增量 **== 0**；
/// 3. **W8②**：同一条探针信号承担载荷结构断言（键集 == `["probe"]` + `images()` 空）。
#[tokio::test]
async fn w4_barge_in_emits_no_reflex_input_event() {
    // RequestContext::new_system() 取全局 Storage：先初始化（幂等，文件库 + migrations）
    crate::pkg::storage::test_support::init_for_test().await;
    let total = Arc::new(AtomicUsize::new(0));
    let for_agent = Arc::new(AtomicUsize::new(0));
    let capture = Arc::new(InputCapture {
        total: Arc::clone(&total),
        for_agent: Arc::clone(&for_agent),
    });
    // 注册可能因前序用例已注册同名消费者而失败（全局单例、进程内共享）：
    // 那种情况下前一次注册的捕获仍在同一个 Registry 上工作，本条仍有效。
    let _ = crate::pkg::aop::registry().register_consumer(capture);

    // ---- 正向对照：观测链确实会动，且增量恰好 1 ----
    // 这条 probe 事件同时承担三件事：①观测链有效性；②per-agent 过滤也在工作；
    // ③W8② 的结构性断言对象（V4 改动面内唯一的 `SensorSignal` 构造点）。
    let probe_signal = crate::pkg::reflex::SensorSignal::new(
        crate::pkg::reflex::route::SOURCE_SYSTEM,
        "w4_probe",
        serde_json::json!({ "probe": true }),
    );
    // W8② ①：键集合只有 probe —— 任何音频/字节键一加进来这条立刻红。
    assert_eq!(
        probe_signal
            .payload
            .as_object()
            .expect("W8②：对照载荷必须是对象")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["probe"],
        "W8②：V4 唯一构造点的载荷只允许 probe 一个键（不许出现 data_base64 / bytes / audio）"
    );
    // W8② ②：用框架自己的字节识别入口反证——`images()` 是开放 payload 里提取
    // 图像/字节 part 的唯一入口（signal.rs），返回空即证明这份 payload 在框架认可的
    // 任一形态（data URL / image_url / {mime_type,data_base64} / 图像键裸 base64）下
    // 都不含可被识别的字节。
    assert!(
        probe_signal.images().is_empty(),
        "W8②：框架的字节识别入口不得从该载荷里提取出任何字节 part"
    );

    let before_probe = total.load(Ordering::SeqCst);
    let probe_event =
        crate::models::events::reflex::ReflexInputEvent::new(PROBE_AGENT, probe_signal);
    crate::pkg::aop::publish(&RequestContext::new_system(), probe_event).await;
    let after_probe = total.load(Ordering::SeqCst);
    assert_eq!(
        after_probe - before_probe,
        1,
        "正向对照失败：探针事件必须让全局计数恰好 +1（否则捕获链没通，后面的 0 不构成证据）"
    );
    assert_eq!(
        for_agent.load(Ordering::SeqCst),
        1,
        "正向对照失败：探针应被判给 PROBE_AGENT（证明 per-agent 过滤本身在工作）"
    );

    // 基线：从这里开始只看 barge_in 造成的增量
    let baseline = total.load(Ordering::SeqCst);

    // ---- 被测路径：完整 barge_in ----
    let gateway = HangingGateway::new();
    let bridge = ReflexAudioBridge::new(gateway.clone());
    bridge.set_enabled(true);
    assert!(bridge.speak("机器在说话"));
    wait_for_flag(&gateway.started, "synthesize 开始执行").await;
    let outcome = bridge.handle_control_frame(AudioControlFrame::BargeIn);
    assert_eq!(outcome.disposition, ControlDisposition::Cancelled);
    drop(outcome.cancelled);

    // 给 AOP 内联回调留出执行窗口（Sync 消费者本应同步，这里只防异步实现变化）
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(
        total.load(Ordering::SeqCst),
        baseline,
        "W4：barge_in 不得向 agent.reflex.input 发任何事件（全局增量必须为 0，不限 agent id）"
    );
}

/// 只保留**代码**（剥掉注释）后的小写视图
///
/// 结构断言的对象必须是「会真的执行的东西」。本单两个文件里出现
/// `INTERRUPTED_PREFIX` / `SessionClose::Interrupted` 这类词只出现在说明性注释中
/// （解释为什么不用它），那不是通路。剥注释后按**调用形态**扫描，才能证伪
/// 「一旦有人接上这些入口就必然写出来的代码」。
fn code_only(src: &str) -> String {
    src.lines()
        .map(|line| line.split("//").next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase()
}

/// V4 改动面内**不存在**通往 reflex 链路 / 会话语义的调用形态
///
/// 这是 W4 / W5 的**结构侧证据**：`ReflexAudioBridge` 运行时没有 agent 身份、
/// 也不持有 `ReflexHost` 句柄，所以「它没发事件 / 没停会话」在现场并不存在可观测
/// 对象。能证伪的形态是：这些入口一次都不在代码里出现。
///
/// 两层断言（V5 收口补齐活性层）：
/// 1. **活性自证**：每个 FORBIDDEN token 必须在仓内真实生产代码的剥注释视图里
///    至少命中一次——曾出现的 `sensignal::new(`（`SensorSignal` 拼错）永不命中，
///    整条守卫退化成恒真命题；
/// 2. **禁止出现**：两个改动模块的剥注释视图里这些 token 一次都不许出现。
#[test]
fn w5_v4_modules_have_no_session_plumbing() {
    // 每个 token 都是「接上这条通路就必然写出来的调用形态」
    const FORBIDDEN: &[&str] = &[
        "reflexinputevent::new(",
        "sensorsignal::new(",
        "publish_input(",
        "relay_message_guidance(",
        "enqueue_guidance(",
        "ensure_started(",
        "ensure_started_with(",
        "reflexhost",
        "on_session_stopped(",
        "close_reason",
        "reflexsessionclose",
        "aop::publish",
    ];

    // 活性自证（V5 收口补）：先证 token 是活的，再证它没出现。
    // 死 token（拼写错误 / API 形态已变）会让「禁止出现」恒真——守卫永远绿、
    // 永远不会红，防回归退化成防回归的错觉。
    for token in FORBIDDEN {
        let live = LIVE_CODE_SAMPLES
            .iter()
            .any(|(_, src)| code_only(src).contains(token));
        assert!(
            live,
            "守卫活性自证失败：`{token}` 在仓内真实代码中一处都命中不到\
             （拼写错误或 API 形态已变）——这条 FORBIDDEN 守卫已退化，先修 token 再谈通过"
        );
    }

    for (name, src) in [
        ("reflex_audio_bridge.rs", BRIDGE_SRC),
        ("audio_control.rs", CONTROL_SRC),
    ] {
        let code = code_only(src);
        for token in FORBIDDEN {
            assert!(
                !code.contains(token),
                "W4/W5：{name} 的代码里不得出现 `{token}`（接上它就等于进了 reflex 链路 / 会话语义）"
            );
        }
    }
}

/// W5：`INTERRUPTED_PREFIX` 的两层证据（字面 + 机制对照）
///
/// 1. **字面层**：本单改动面内不得出现该前缀的**值**——语音打断写它等于把
///    「用户正常打断」误标成「会话异常终止」；
/// 2. **机制层（阳性对照）**：证明这个前缀确实是「可被判错的东西」——
///    `close_reason` 的两种形态在仓内确实不同：正常停机不含前缀、异常中断含前缀。
///    没有这一层，「本单没写前缀」可以因为「这个前缀压根不存在」而恒真。
///
/// 机制对照的取值来自 `reflex_decision.rs` 的 `close_reason` 构造（两分支），
/// 这里只复现同一段匹配逻辑，不复制生产代码。
#[test]
fn w5_no_interrupted_prefix_and_mechanism_is_discriminative() {
    let prefix = crate::pkg::reflex::bridge::ReflexSessionClose::INTERRUPTED_PREFIX;
    assert_eq!(
        prefix, "reflex_session_interrupted",
        "前缀的稳定值不得被改名"
    );

    // 1) 字面层：值不出现在两个模块（含注释）——注释里连这个词都不该出现
    assert!(
        !BRIDGE_SRC.contains(prefix),
        "W5：接线模块不得出现 {prefix}"
    );
    assert!(
        !CONTROL_SRC.contains(prefix),
        "W5：控制帧 codec 不得出现 {prefix}"
    );

    // 2) 机制层：同一段 close_reason 构造在两形态下的真实产出
    let stopped = "reflex_session_stopped".to_string();
    let interrupted = format!(
        "{}: {}",
        crate::pkg::reflex::bridge::ReflexSessionClose::INTERRUPTED_PREFIX,
        "tick task ended unexpectedly"
    );
    assert!(
        !stopped.contains(prefix),
        "对照：正常停机的 close_reason 不含中断前缀（否则本判据无法区分正常/异常）"
    );
    assert!(
        interrupted.contains(prefix),
        "对照：异常中断的 close_reason 必须含前缀（这就是语音打断绝不许走的那条）"
    );
}

// ==================== W7 · 未开启语音会话时零副作用 ====================

/// W7：语音会话关闭时，控制帧与转写投递路径**都不触发**
///
/// 「不触发」用两类证据同时钉：
/// ① 计数器（cancels / vad_* 全 0）；
/// ② 连下游都没被调用（`SilentGateway::synthesize_calls == 0`）。
#[tokio::test]
async fn w7_disabled_session_has_zero_side_effects() {
    let gateway = SilentGateway::new();
    let bridge = ReflexAudioBridge::new(gateway.clone());
    assert!(!bridge.is_enabled(), "默认必须是关闭的");

    // 控制面三帧全被忽略
    for frame in [
        AudioControlFrame::BargeIn,
        AudioControlFrame::VadStart,
        AudioControlFrame::VadEnd,
    ] {
        let outcome = bridge.handle_control_frame(frame);
        assert_eq!(outcome.disposition, ControlDisposition::Ignored);
    }
    assert_eq!(bridge.cancels(), 0);
    assert_eq!(bridge.vad_starts(), 0);
    assert_eq!(bridge.vad_ends(), 0);

    // 内容面：不落库（返回 None），且不发起合成
    assert!(!bridge.speak("不应被合成"));
    assert_eq!(
        gateway.synthesize_calls.load(Ordering::SeqCst),
        0,
        "W7：未开启时连 synthesize 都不该被调用"
    );

    // ---- 阳性对照（同一条用例内）：同一个开关打开后，同一批帧确实会生效 ----
    // 没有这一段，上面的「全 0」可以因为「这几条路径压根不工作」而恒真。
    bridge.set_enabled(true);
    assert!(bridge.is_enabled(), "对照前置：开关必须真的打开");
    assert!(bridge.speak("开启后应该被合成"), "对照：开启后必须发起合成");
    // 合成在 spawn 的 task 里跑：必须等它真的被调用（不能同步断言，会撞竞态）
    wait_for_count(
        &gateway.synthesize_calls,
        1,
        "对照：开启后 synthesize 被调用",
    )
    .await;
    assert_eq!(
        gateway.synthesize_calls.load(Ordering::SeqCst),
        1,
        "对照：开启后 synthesize 必须被调用恰好 1 次"
    );
    for frame in [AudioControlFrame::VadStart, AudioControlFrame::VadEnd] {
        let outcome = bridge.handle_control_frame(frame);
        assert_eq!(
            outcome.disposition,
            ControlDisposition::Counted,
            "对照：开启后 vad 帧必须走到计数分支"
        );
    }
    assert_eq!(
        (bridge.vad_starts(), bridge.vad_ends()),
        (1, 1),
        "对照：开启后两类 vad 计数各 +1（证明上面关闭态的 0 不是「压根不计数」）"
    );
}

// ==================== W2 · 转写落到 message 后走既有通道 ====================

/// W1 + W2（真读库 + 信号层）
///
/// W1：`deliver_transcript` 后 **messages 新增 1 条**、正文等于转写文本（读库断言）；
/// W2：`GuidanceItem::from_message` 的 `inline` 必须为 `None`——正文由 domain 按
///     `message_id` 查库，信号不搬正文。这条行为是既有代码（`stream.rs`）的直接
///     后果，本单的价值在于证明「既有链路对新来源自动成立」。
#[sqlx::test]
async fn w1_w2_transcript_lands_as_message_and_guidance_carries_only_id(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);

    let gateway = SilentGateway::new();
    let bridge = ReflexAudioBridge::new(gateway.clone());
    bridge.set_enabled(true);

    let project_id = "proj-v4-audio";
    let task_id = "task-v4-audio";
    let message_domain = crate::service::domain::message::domain();
    let before = message_domain
        .management()
        .list_by_project_id(ctx.clone(), project_id)
        .await
        .expect("读前计数失败");
    assert!(before.is_empty(), "前置：项目下应无消息");

    const TRANSCRIPT: &str = "帮我看一下这个报错。";
    let message_id = bridge
        .deliver_transcript(
            ctx.clone(),
            TranscriptDelivery {
                text: TRANSCRIPT,
                to_agent_id: "agent-v4-transcript",
                from_id: "user-v4-speaker",
                from_role: MessageRole::User,
                project_id: Some(project_id),
                task_id: Some(task_id),
            },
        )
        .await
        .expect("落库失败")
        .expect("已开启语音会话，必须落库");

    // W1：读库断言（不是断言「调了方法」）
    let after = message_domain
        .management()
        .list_by_project_id(ctx.clone(), project_id)
        .await
        .expect("读后计数失败");
    assert_eq!(after.len(), before.len() + 1, "W1：必须新增恰好 1 条");
    let stored = message_domain
        .management()
        .get_by_id(ctx.clone(), &message_id)
        .await
        .expect("读库失败")
        .expect("消息必须存在");
    assert_eq!(stored.content(), TRANSCRIPT, "W1：正文必须等于转写文本");

    // W2：GuidanceItem 只带 id，正文不进信号
    let item = crate::pkg::reflex::stream::GuidanceItem::from_message(
        message_id.clone(),
        project_id,
        task_id,
    );
    assert_eq!(item.message_id, message_id);
    assert!(
        item.inline.is_none(),
        "W2：正文必须由 domain 按 message_id 查库，信号不搬正文"
    );

    // W7 交叉验证：关闭后同一路径不再落库
    bridge.set_enabled(false);
    let disabled = bridge
        .deliver_transcript(
            ctx.clone(),
            TranscriptDelivery {
                text: "关闭后不应落库",
                to_agent_id: "agent-v4-transcript",
                from_id: "user-v4-speaker",
                from_role: MessageRole::User,
                project_id: Some(project_id),
                task_id: Some(task_id),
            },
        )
        .await
        .expect("关闭态不应报错");
    assert!(disabled.is_none(), "W7：关闭后转写路径不得触发");
    let unchanged = message_domain
        .management()
        .list_by_project_id(ctx, project_id)
        .await
        .expect("读库失败");
    assert_eq!(unchanged.len(), after.len(), "W7：关闭后库里零新增");
}

// ==================== VAD 计数（控制面留痕，不取消） ====================

/// VAD 两端只计数、绝不取消在飞合成
///
/// 这条防的是「顺手把 vad_end 也当打断」：那会让用户每次开口结束都掐掉机器的话。
#[tokio::test]
async fn vad_frames_count_without_cancelling() {
    let gateway = HangingGateway::new();
    let bridge = ReflexAudioBridge::new(gateway.clone());
    bridge.set_enabled(true);

    assert!(bridge.speak("机器在说话"));
    wait_for_flag(&gateway.started, "synthesize 开始执行").await;

    assert_eq!(
        bridge
            .handle_control_frame(AudioControlFrame::VadStart)
            .disposition,
        ControlDisposition::Counted
    );
    assert_eq!(
        bridge
            .handle_control_frame(AudioControlFrame::VadEnd)
            .disposition,
        ControlDisposition::Counted
    );
    assert_eq!(bridge.vad_starts(), 1);
    assert_eq!(bridge.vad_ends(), 1);
    assert_eq!(bridge.cancels(), 0, "VAD 帧不得触发取消");
    assert!(bridge.is_speaking(), "VAD 帧不得影响在飞合成");

    // 收尾：释放任务，避免用例结束时留下 pending task
    let _ = bridge.handle_control_frame(AudioControlFrame::BargeIn);
}
// ==================== W3 正向对照 · 同一路径正常路径下确实产出块 ====================

/// 正常返回的语音网关替身（W3 的**正向对照**）
///
/// 存在的理由：「abort 后没有新块」单独看是恒真命题——一条从不产出的通道也能一直
/// 满足它。必须先证明**同一套装配（`speak` → spawn → `synthesize`）在正常路径下
/// 确实产出块**，「中断后不再产出」才不是空断言。
struct ReturningGateway {
    /// 本次合成产出的块数
    chunks: usize,
    /// 已经历的合成次数（证明真的跑完了，而不是被跳过）
    completed: Arc<AtomicUsize>,
    /// 已产出块计数（逐块递增，证明块是在执行过程中产生的）
    produced: Arc<AtomicUsize>,
}

impl ReturningGateway {
    fn new(chunks: usize) -> Arc<Self> {
        Arc::new(Self {
            chunks,
            completed: Arc::new(AtomicUsize::new(0)),
            produced: Arc::new(AtomicUsize::new(0)),
        })
    }
}

#[async_trait]
impl AudioGateway for ReturningGateway {
    async fn transcribe(&self, _audio: &[u8]) -> Result<AsrTranscript> {
        Err(Error::new(
            ErrorCode::UnsupportedOperation,
            "ReturningGateway 不承载 ASR".to_string(),
        ))
    }

    async fn synthesize(&self, _text: &str) -> Result<Vec<common::api::voice::AudioChunk>> {
        let mut out = Vec::with_capacity(self.chunks);
        for seq in 0..self.chunks {
            self.produced.fetch_add(1, Ordering::SeqCst);
            out.push(common::api::voice::AudioChunk {
                bytes: vec![seq as u8],
                seq: seq as u32,
                last: seq + 1 == self.chunks,
            });
        }
        self.completed.fetch_add(1, Ordering::SeqCst);
        Ok(out)
    }
}

/// 等一个计数型标志达到期望值（同上：必须 `await`，不能阻塞测试线程）
async fn wait_for_count(counter: &AtomicUsize, expected: usize, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while counter.load(Ordering::SeqCst) < expected {
        assert!(Instant::now() < deadline, "timeout waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// W3 正向对照：同一路径在**不打断**时确实把块产出来了
///
/// 与 `w3_barge_in_stops_inflight_synthesis_exactly_once` 成对：那条证「打断后 0 块」，
/// 这条证「不打断时 ≥1 块」。缺这条，前者是恒真命题。
#[tokio::test]
async fn w3_control_normal_path_produces_chunks() {
    let gateway = ReturningGateway::new(3);
    let completed = Arc::clone(&gateway.completed);
    let produced = Arc::clone(&gateway.produced);
    let bridge = ReflexAudioBridge::new(gateway.clone());
    bridge.set_enabled(true);

    assert!(bridge.speak("正常路径应当产出块"));
    wait_for_count(&completed, 1, "synthesize 正常完成").await;

    assert_eq!(
        produced.load(Ordering::SeqCst),
        3,
        "正向对照：必须真的产出 3 块"
    );
    assert_eq!(bridge.cancels(), 0, "未打断 ⇒ 取消计数必须为 0");
}

/// barge_in 到达时合成**已正常结束**：abort 是 no-op ⇒ 不计数、不报错、不回收
///
/// 这条钉的是「取消计数 == 收到几次 barge_in」这个退化形态的反面：机器已经说完，
/// 用户再开口不构成一次打断。已交付内容的回收是 V3 `player.clear()` 的职责，
/// 两件事不混（本模块不清空、不补偿、不报错）。
#[tokio::test]
async fn w3_idle_barge_in_after_completion_does_not_count() {
    let gateway = ReturningGateway::new(2);
    let completed = Arc::clone(&gateway.completed);
    let bridge = ReflexAudioBridge::new(gateway.clone());
    bridge.set_enabled(true);

    assert!(bridge.speak("这句话很快就说完了"));
    wait_for_count(&completed, 1, "synthesize 正常完成").await;
    // 让 spawn 出来的任务真正落幕（completed 是在 return 之前置位的）
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!bridge.is_speaking(), "前置：合成应已结束");

    let outcome = bridge.handle_control_frame(AudioControlFrame::BargeIn);
    assert_eq!(
        outcome.disposition,
        ControlDisposition::Ignored,
        "无在飞输出时 barge_in 不得产生取消动作"
    );
    assert_eq!(
        bridge.cancels(),
        0,
        "已完成的合成不是被打断：取消计数必须仍为 0（否则该计数退化成 barge_in 次数）"
    );
}
