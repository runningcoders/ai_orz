//! B1 用例：`voice/asr` / `voice/tts/stream` / `voice/control` 三条路由的后端判据
//!
//! 判据编号与任务书 `B1-1` ~ `B1-6` 一一对应，测试名带编号便于逐条对证据。
//!
//! # 全部离线
//!
//! 每条用例都用 DAO 替身，**不打真下游、不连 DB**。真 HTTP 级 B1-4 验证明确不做
//! （需真 TTS 挂住，成本高且打真下游），已登记为未做项。

use super::asr::AsrRequest;
use super::asr::ProviderMeta;
use super::asr::handle_asr_with;
use super::control::ControlResponse;
use super::control::handle_control_with;
use super::control::parse_frame;
use super::tts_stream::TtsFrame;
use super::tts_stream::build_stream;
use super::tts_stream::chunk_to_frame;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::pkg::provider::audio_transport::AudioHttpRequest;
use crate::pkg::provider::audio_transport::AudioHttpResponse;
use crate::pkg::provider::audio_transport::AudioHttpStream;
use crate::pkg::provider::audio_transport::AudioTransport;
use crate::service::dao::audio::{AsrDao, AudioChunkStream, TtsDao, TtsDaoImpl};
use crate::service::domain::runtime::reflex_audio_bridge::ReflexAudioBridge;
use async_trait::async_trait;
use common::api::voice::AudioChunk;
use common::error::{Error, ErrorCode, Result};
use futures_util::StreamExt;
use sqlx::sqlite::SqlitePool;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// ==================== 测试替身 ====================

/// ASR 计数替身：**证「发起了几次」而不是「返回了什么形状」**
///
/// 这是 B1-2 的证据内核：形状对了但根本没发请求，是最典型的假绿。
struct CountingAsrDao {
    calls: AtomicUsize,
    transcript: AsrTranscript,
}

impl CountingAsrDao {
    fn new(text: &str, sentences: Vec<&str>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            transcript: AsrTranscript {
                text: text.to_string(),
                sentences: sentences.into_iter().map(str::to_string).collect(),
            },
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl AsrDao for CountingAsrDao {
    async fn transcribe(&self, _ctx: RequestContext, _audio: &[u8]) -> Result<AsrTranscript> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.transcript.clone())
    }
}

/// TTS 流式替身：产出固定块序列（含终结帧）
struct StreamingTtsDao {
    blocks: Vec<Vec<u8>>,
    synthesize_calls: AtomicUsize,
    stream_calls: AtomicUsize,
}

impl StreamingTtsDao {
    fn new(blocks: Vec<Vec<u8>>) -> Self {
        Self {
            blocks,
            synthesize_calls: AtomicUsize::new(0),
            stream_calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl TtsDao for StreamingTtsDao {
    async fn synthesize(&self, _ctx: RequestContext, _text: &str) -> Result<Vec<AudioChunk>> {
        self.synthesize_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .blocks
            .iter()
            .enumerate()
            .map(|(index, bytes)| AudioChunk {
                bytes: bytes.clone(),
                seq: index as u32,
                last: false,
            })
            .chain(std::iter::once(AudioChunk {
                bytes: Vec::new(),
                seq: self.blocks.len() as u32,
                last: true,
            }))
            .collect())
    }

    async fn synthesize_stream(
        &self,
        _ctx: RequestContext,
        _text: &str,
    ) -> Result<AudioChunkStream> {
        self.stream_calls.fetch_add(1, Ordering::SeqCst);
        // 显式覆写：不进 trait 默认实现。B1-3 要断言「走的是流式那条」。
        let blocks = &self.blocks;
        let terminal_seq = blocks.len() as u32;
        let items: Vec<Result<AudioChunk>> = blocks
            .iter()
            .enumerate()
            .map(|(index, bytes)| {
                Ok(AudioChunk {
                    bytes: bytes.clone(),
                    seq: index as u32,
                    last: false,
                })
            })
            .chain(std::iter::once(Ok(AudioChunk {
                bytes: Vec::new(),
                seq: terminal_seq,
                last: true,
            })))
            .collect();
        Ok(Box::pin(futures_util::stream::iter(items)))
    }
}

/// **挂住的** TTS 替身：`synthesize` 永不返回 ⇒ 造出可被 abort 的在飞句柄
///
/// ⚠️ 必须是 `pending()` **真挂住**，不能是「快速返回一个已完成任务」：
/// `AudioPlayback::cancel()` 先判 `handle.is_finished()`，已完成则返回 `None`
/// **且不计数**（`reflex_audio_bridge.rs:157-164`）⇒ 造已完成句柄会让
/// `cancels()` 永远为 0，用例变成偶发失败。
struct HangingTtsDao;

#[async_trait]
impl TtsDao for HangingTtsDao {
    async fn synthesize(&self, _ctx: RequestContext, _text: &str) -> Result<Vec<AudioChunk>> {
        std::future::pending::<Result<Vec<AudioChunk>>>().await
    }
}

/// **慢流** transport：吐完第一块后**永不结束**
///
/// # 为什么必须是「不结束的流」，而不是「`send()` panic」
///
/// 我第一版写的是 `send()` 直接 `unimplemented!()`，以为能封住「落到默认实现」。
/// **实测证明那样不构成证伪**：聚合版 `pkg::provider::audio::synthesize` 内部就是
/// `synthesize_stream(...)` + collect（`audio.rs:554`），**两条路径都走 `send_stream`**，
/// 所以 `send()` 一次都不会被调用，删掉覆写照样通过。
///
/// 真正的差异在**时序**，不在调用哪个方法：
/// - 真流式：拿到第一块就返回，**不等流结束**；
/// - 聚合后转流：必须把整条流 collect 完才返回，**首块被压住**。
///
/// 所以本替身在第一块之后 `pending()` 永不结束：真覆写能在超时窗口内交出第一块，
/// 落到默认实现则永远挂住 ⇒ `timeout` 打红。这是可证伪的。
struct SlowStreamTransport {
    first_chunk: Vec<u8>,
}

impl std::fmt::Debug for SlowStreamTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SlowStreamTransport")
    }
}

#[async_trait]
impl AudioTransport for SlowStreamTransport {
    async fn send(&self, _request: AudioHttpRequest) -> Result<AudioHttpResponse> {
        // 真流式路径不调它；若默认实现将来改成「先聚合再转流」也别让它悄悄成功。
        unimplemented!("本替身只服务流式路径")
    }

    async fn send_stream(&self, _request: AudioHttpRequest) -> Result<AudioHttpStream> {
        let first = self.first_chunk.clone();
        // 第一块 + 永不结束（模拟「下游还在合成，但首块已经可以播了」）
        let head = futures_util::stream::once(async move { Ok(first) });
        let tail = futures_util::stream::pending::<Result<Vec<u8>>>();
        let body: crate::pkg::provider::audio_transport::AudioByteStream = Box::pin(
            futures_util::stream::iter(Vec::new())
                .chain(head)
                .chain(tail)
                .map(|item: Result<Vec<u8>>| match item {
                    Ok(bytes) => Ok(bytes),
                    Err(e) => Err(e),
                }),
        );
        Ok(AudioHttpStream { status: 200, body })
    }
}

/// **拒绝请求** transport：任何出站调用都 panic
///
/// # 它守的是什么
///
/// 空文本路径**一次请求都不该发**。若空文本分支被挪走或删掉，控制流就会走到
/// provider 层并且真的尝试出站 —— 打到本替身即 panic，用例立刻变红。
///
/// 这是【必修 1】的证伪装置：上一版 `b1_6_2` 用 `StreamingTtsDao` 替身在
/// `synthesize_stream` 里自己链了一个 `last: true` 的块，于是断言的是
/// 「替身守不守契约」而不是「生产实现守不守契约」—— 替身替实现补齐了它没做的
/// 行为，绿得毫无破绽。本版改走真实 `TtsDaoImpl`，替身只负责「证明没发请求」。
struct NoRequestTransport;

impl std::fmt::Debug for NoRequestTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NoRequestTransport")
    }
}

#[async_trait]
impl AudioTransport for NoRequestTransport {
    async fn send(&self, _request: AudioHttpRequest) -> Result<AudioHttpResponse> {
        panic!("空文本不许发请求（send 被调用）");
    }

    async fn send_stream(&self, _request: AudioHttpRequest) -> Result<AudioHttpStream> {
        panic!("空文本不许发请求（send_stream 被调用）");
    }
}

// ==================== B1-1 三条路由注册 ====================

/// B1-1：三条路由都注册到 `protected_routes` 里，且路径与前端常量逐字一致
///
/// 断言形态是**读路由表源码**而不是 grep 全仓：这条要证的是「挂载点正确」，
/// 不是「字符串存在」。三处 assert 分别钉住路径、方法与挂载位置。
#[test]
fn b1_1_three_voice_routes_are_registered() {
    let router_src = include_str!("../../router.rs");

    // 挂载点：必须 .nest("/voice", ...) 在 protected_routes 内
    assert!(
        router_src.contains(".nest(\"/voice\", voice_routes())"),
        "voice 路由没有挂载到 protected_routes"
    );

    // 三条路径
    for (path, verb) in [
        ("\"/asr\"", "post"),
        ("\"/tts/stream\"", "get"),
        ("\"/control\"", "post"),
    ] {
        let needle = format!(".route({path}, {verb}(");
        assert!(router_src.contains(&needle), "缺少路由 {needle}");
    }

    // 与前端常量逐字一致（前端只认这两个路径，改后端等于让前端返工）
    let fe_src = include_str!("../../../frontend/src/api/voice.rs");
    assert!(
        fe_src.contains("/api/v1/voice/tts/stream"),
        "前端 TTS_STREAM_PATH 与服务端路由不一致"
    );
    assert!(
        fe_src.contains("/api/v1/voice/asr"),
        "前端 ASR_UPLOAD_PATH 与服务端路由不一致"
    );
}

/// B1-1（**真构造冒烟**）：把 `voice_routes()` 真造出来，用 `oneshot` 打三条路径
///
/// # 为什么这条不能只用源码 `contains()`
///
/// 上面的 grep 用例证明的是「源码里有这行字」，证明不了**路由真能构造、真能匹配**
/// （比如静态段与路径参数冲突、handler 签名不满足 `Handler`、nest 前缀写错——
/// 这些都能让源码字面正确而路由 404）。任务书 B1-1 的证据形态是
/// 「路由表 grep + **单测实跑**」，两条并存、职能不同：
/// - grep 用例防「前端常量与后端路径漂移」；
/// - 本用例防「路由构造不出来 / 匹配不上」。
///
/// # 判据为什么是「非 404」
///
/// 本测试直接构造 `voice_routes()`，**没有** JWT / RequestContext 中间件，因此
/// handler 的 `Extension<RequestContext>` 抽取必然失败、返回 500（或 4xx）。
/// 那正是「路由已命中」的证据——404 才代表 `path` 压根没注册上。
#[tokio::test]
async fn b1_1_voice_routes_really_match() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let app = crate::router::voice_routes();

    for (method, uri) in [
        ("POST", "/asr"),
        ("GET", "/tts/stream?text=hi"),
        ("POST", "/control"),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = app
            .clone()
            .oneshot(request)
            .await
            .expect("请求不该炸在传输层");
        assert_ne!(
            response.status(),
            StatusCode::NOT_FOUND,
            "{method} {uri} 返回 404 —— 路由没挂上（源码 grep 绿了也没用）"
        );
    }
}

// ==================== B1-2 ASR 真走 DAO ====================

/// B1-2：`voice/asr` 收到 base64 字节 → **真的走 `AsrDao::transcribe`** → 返 text
///
/// 证据形态是 `calls() == 1`（不是断言返回值形状）：形状对了但没发请求是最典型的假绿。
#[tokio::test]
async fn b1_2_asr_actually_calls_dao_transcribe() {
    let dao = CountingAsrDao::new("你好世界", vec!["你好", "世界"]);
    let meta = ProviderMeta {
        id: "prov-asr".to_string(),
        model_name: "qwen-asr".to_string(),
    };
    let audio = b"\x1a\x45\xdf\xa3fake-webm-bytes";
    let request = AsrRequest {
        audio_base64: base64_encode(audio),
        declared_format: Some("webm".to_string()),
        declared_mime: Some("audio/webm;codecs=opus".to_string()),
        agent_id: Some("agent-b1".to_string()),
        project_id: None,
        task_id: None,
    };

    let response = handle_asr_with(&dao, None, ctx().await, &meta, request)
        .await
        .expect("正常路径不该失败");

    assert_eq!(dao.calls(), 1, "DAO 必须被真的调用一次");
    assert_eq!(response.text, "你好世界");
    assert_eq!(response.sentences, vec!["你好", "世界"]);
    assert_eq!(response.provider_id, "prov-asr");
    assert_eq!(response.model_name, "qwen-asr");
    assert_eq!(response.bytes, audio.len());
    // 可诊断字段：前 16 字节的 hex（32 字符）。前 4 字节是 EBML 魔数 `1a45dfa3`，
    // 紧跟 "fake-webm-bytes" 的前 12 字节（`66 61 6b 65 2d 77 65 62 6d 2d 62 79`）。
    // 断言完整 32 字符而不是只断言前缀：只断言前缀的话，「后半截拼错」测不出来。
    assert_eq!(response.magic16, "1a45dfa366616b652d7765626d2d6279");
    assert_eq!(response.magic16.len(), 32, "16 字节 = 32 个 hex 字符");
}

// ==================== B1-3 SSE 帧形状 ====================

/// B1-3：`tts/stream` 吐出的**每一帧**都能被前端 `parse_tts_frame` 同构解析
///
/// 三个字段全部断言（`audio` / `seq` / `last`）。关键在证据形态：
/// - 驱动的是生产函数 `build_stream`（内部 `frames_of` + `chunk_to_frame`），
///   测试**不另写一份编码**，否则测的不是生产代码；
/// - 断言走「帧 → JSON → 反序列化回 `TtsFrame`」这一圈：字段名改一个字、
///   类型从 `u32` 变 `u64`，这里立刻红。
#[tokio::test]
async fn b1_3_every_sse_frame_matches_frontend_parser() {
    let dao = StreamingTtsDao::new(vec![b"AAA".to_vec(), b"BB".to_vec()]);
    let frames = build_stream(&dao, ctx().await, "说点什么")
        .await
        .expect("流式装配不该失败");

    let mut stream = std::pin::pin!(frames);
    let mut parsed: Vec<TtsFrame> = Vec::new();
    while let Some(frame) = stream.next().await {
        // 生产序列化器 → 前端解析器同构的反序列化
        let json = serde_json::to_string(&frame).expect("帧必须可序列化");
        let back: TtsFrame = serde_json::from_str(&json)
            .unwrap_or_else(|e| panic!("帧不是 parse_tts_frame 能解析的形状：{e} / {json}"));
        // 序列化往返必须无损（三个字段逐一比对）
        assert_eq!(back.audio, frame.audio);
        assert_eq!(back.seq, frame.seq);
        assert_eq!(back.last, frame.last);
        parsed.push(back);
    }

    assert_eq!(parsed.len(), 3, "2 块音频 + 1 终结帧");
    assert_eq!(parsed[0].audio, base64_encode(b"AAA"));
    assert_eq!(parsed[0].seq, 0);
    assert!(!parsed[0].last);
    assert_eq!(parsed[1].audio, base64_encode(b"BB"));
    assert_eq!(parsed[1].seq, 1);
    assert!(!parsed[1].last);
    // 终结帧：empty audio + last=true + 序号递增
    assert_eq!(parsed[2].audio, "", "终结帧 audio 必须是空串");
    assert_eq!(parsed[2].seq, 2);
    assert!(parsed[2].last);

    // 走的是流式那条，不是聚合版
    assert_eq!(dao.stream_calls.load(Ordering::SeqCst), 1);
}

/// B1-3 附加：`chunk_to_frame` 与手工构造的期望值一致（纯函数级）
#[test]
fn b1_3_chunk_to_frame_round_trips() {
    let chunk = AudioChunk {
        bytes: vec![0xff, 0xf3, 0xe4, 0xc4],
        seq: 7,
        last: false,
    };
    let frame = chunk_to_frame(&chunk);
    assert_eq!(frame.seq, 7);
    assert!(!frame.last);
    assert_eq!(base64_decode(&frame.audio), vec![0xff, 0xf3, 0xe4, 0xc4]);
}

// ==================== B1-4 控制帧三层证据 ====================

/// B1-4 ① 单元层：独立实例 + `set_enabled(true)` + **挂住的**替身造在飞句柄
/// ⇒ `barge_in` 打到桥上 `cancels() == 1`
#[tokio::test]
async fn b1_4_layer1_barge_in_cancels_in_flight_and_counts() {
    let bridge = Arc::new(ReflexAudioBridge::new(Arc::new(HangingTtsDao)));
    bridge.set_enabled(true);
    assert_eq!(bridge.cancels(), 0);

    // 造在飞句柄：speak 内部 tokio::spawn 掉一个永不返回的 synthesize
    assert!(
        bridge.speak(ctx().await, "长文本"),
        "speak 应当发起一次合成"
    );
    assert!(bridge.is_speaking(), "刚发起时应在飞");

    let frame = parse_frame(&serde_json::json!({"kind": "barge_in"})).expect("合法控制帧");
    let response = handle_control_with(bridge.as_ref(), frame).expect("控制不该失败");

    assert_eq!(response.disposition, ControlResponse::CANCELLED);
    assert_eq!(bridge.cancels(), 1, "abort 必须真的打出去并计数");
}

/// B1-4 ② 持久层：**同一实例**第二次调用仍读到 1（跨请求持久，不是局部变量）
#[tokio::test]
async fn b1_4_layer2_counter_persists_across_calls() {
    let bridge = Arc::new(ReflexAudioBridge::new(Arc::new(HangingTtsDao)));
    bridge.set_enabled(true);
    bridge.speak(ctx().await, "第一次");
    let frame = || parse_frame(&serde_json::json!({"kind": "barge_in"})).expect("合法");

    handle_control_with(bridge.as_ref(), frame()).expect("第一次");
    assert_eq!(bridge.cancels(), 1);

    // 同一实例第二次：无在飞句柄 ⇒ Ignored 且计数不动
    let second = handle_control_with(bridge.as_ref(), frame()).expect("第二次");
    assert_eq!(second.disposition, ControlResponse::IGNORED_IDLE);
    assert_eq!(bridge.cancels(), 1, "无在飞时不许递增");
}

/// B1-4 ③ 会话层：**重建包装实例仍共享同一 Agent 的会话运行态**
///
/// 每次请求现场装配新网关（配置变更即生效），运行态挂在 Agent 载体上
/// （`AgentRuntimeInfo.voice`），不因重建丢失在飞句柄与控制计数。
#[tokio::test]
async fn b1_4_layer3_rebuilt_bridge_shares_session_state() {
    let session = Arc::new(crate::pkg::voice_session::VoiceSessionState::new());
    let first = ReflexAudioBridge::with_session(Arc::new(HangingTtsDao), session.clone());
    first.set_enabled(true);
    assert!(first.speak(ctx().await, "进行中"), "首次应发起合成");
    assert!(first.is_speaking(), "在飞任务应存在");

    // 下一次请求：网关重新构造，但会话状态取自同一 Agent 载体
    let second = ReflexAudioBridge::with_session(Arc::new(SilentTtsDao), session.clone());
    assert!(second.is_enabled(), "会话开关应随载体共享");
    assert!(second.is_speaking(), "在飞任务应随载体共享");
    let frame = parse_frame(&serde_json::json!({"kind": "barge_in"})).expect("合法");
    let response = handle_control_with(&second, frame).expect("不该失败");
    assert_eq!(response.disposition, ControlResponse::CANCELLED);
    assert_eq!(first.cancels(), 1, "取消计数应写回同一会话状态");
}

/// B1-4 ③ 配套：会话运行态**按 Agent 隔离**，Agent 条目回收后重置
#[tokio::test]
async fn b1_4_voice_state_is_per_agent_and_recycled() {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;

    let manager = AgentRuntimeStateManager::global();
    let agent_a = "agent-b1-4-state-a";
    let agent_b = "agent-b1-4-state-b";
    manager.remove(agent_a);
    manager.remove(agent_b);

    let state_a = manager.voice_state(agent_a);
    let state_b = manager.voice_state(agent_b);
    assert!(
        !Arc::ptr_eq(&state_a, &state_b),
        "不同 Agent 的语音会话状态必须隔离"
    );
    state_a.set_enabled(true);
    state_a.inc_vad_start();
    assert!(!state_b.is_enabled(), "一个 Agent 开启不影响另一个");
    assert_eq!(state_b.vad_starts(), 0);

    manager.remove(agent_a);
    let state_a_after = manager.voice_state(agent_a);
    assert!(
        !Arc::ptr_eq(&state_a, &state_a_after),
        "remove 回收条目后再次获取应是新会话状态"
    );
    assert!(!state_a_after.is_enabled(), "回收后开关重置");
    assert_eq!(state_a_after.vad_starts(), 0, "回收后计数重置");
    manager.remove(agent_b);
}

/// B1-4 **正向对照**：无在飞句柄时 `barge_in` ⇒ `Ignored` 且计数不动
///
/// 防「恒为 1」的假绿：如果实现里无条件 `fetch_add`，上一条仍会过，这条会红。
#[tokio::test]
async fn b1_4_positive_control_no_in_flight_does_not_count() {
    let bridge = Arc::new(ReflexAudioBridge::new(Arc::new(SilentTtsDao)));
    bridge.set_enabled(true);
    assert!(!bridge.is_speaking(), "无在飞");

    let frame = parse_frame(&serde_json::json!({"kind": "barge_in"})).expect("合法");
    let response = handle_control_with(bridge.as_ref(), frame).expect("不该失败");

    assert_eq!(response.disposition, ControlResponse::IGNORED_IDLE);
    assert_eq!(bridge.cancels(), 0, "无在飞时计数必须不动");
}

/// B1-4 **四态分发**：四条独立断言（合并会掩盖单条失效）
#[tokio::test]
async fn b1_4_four_dispositions_are_distinct() {
    // ① 未 enable ⇒ ignored_not_enabled
    {
        let bridge = ReflexAudioBridge::new(Arc::new(SilentTtsDao));
        assert!(!bridge.is_enabled(), "默认必须关闭");
        let frame = parse_frame(&serde_json::json!({"kind": "barge_in"})).expect("合法");
        let response = handle_control_with(&bridge, frame).expect("不该失败");
        assert_eq!(response.disposition, ControlResponse::IGNORED_NOT_ENABLED);
    }
    // ② enable 但无在飞 ⇒ ignored_idle
    {
        let bridge = ReflexAudioBridge::new(Arc::new(SilentTtsDao));
        bridge.set_enabled(true);
        let frame = parse_frame(&serde_json::json!({"kind": "barge_in"})).expect("合法");
        let response = handle_control_with(&bridge, frame).expect("不该失败");
        assert_eq!(response.disposition, ControlResponse::IGNORED_IDLE);
    }
    // ③ 在飞 ⇒ cancelled
    {
        let bridge = ReflexAudioBridge::new(Arc::new(HangingTtsDao));
        bridge.set_enabled(true);
        assert!(bridge.speak(ctx().await, "说"));
        let frame = parse_frame(&serde_json::json!({"kind": "barge_in"})).expect("合法");
        let response = handle_control_with(&bridge, frame).expect("不该失败");
        assert_eq!(response.disposition, ControlResponse::CANCELLED);
    }
    // ④ vad_* ⇒ counted（两个 kind 各自计数，互不串）
    {
        let bridge = ReflexAudioBridge::new(Arc::new(SilentTtsDao));
        bridge.set_enabled(true);
        let start = parse_frame(&serde_json::json!({"kind": "vad_start"})).expect("合法");
        let response = handle_control_with(&bridge, start).expect("不该失败");
        assert_eq!(response.disposition, ControlResponse::COUNTED);
        assert_eq!(bridge.vad_starts(), 1);
        assert_eq!(bridge.vad_ends(), 0);

        let end = parse_frame(&serde_json::json!({"kind": "vad_end"})).expect("合法");
        let response = handle_control_with(&bridge, end).expect("不该失败");
        assert_eq!(response.disposition, ControlResponse::COUNTED);
        assert_eq!(bridge.vad_ends(), 1);
    }
}

// ==================== B1-5 声明与字节不一致 ====================

/// B1-5：`declared_format` 与真实字节**不一致时照常转写、只留痕不拦**
///
/// 传 `wav` 声明 + WebM 字节。这条是「拦 mime 会拦下能直通的合法 WebM」的
/// 回归网：如果哪天有人给 handler 加一句 mime 校验，这条立刻红。
#[tokio::test]
async fn b1_5_declared_format_mismatch_is_traced_not_blocked() {
    let dao = CountingAsrDao::new("转写成功", vec!["转写成功"]);
    let meta = ProviderMeta {
        id: "prov-asr".to_string(),
        model_name: "qwen-asr".to_string(),
    };
    // 真实字节是 WebM/Opus（EBML 魔数），声明却是 wav
    let webm_bytes = b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81webm-opus-payload";
    let request = AsrRequest {
        audio_base64: base64_encode(webm_bytes),
        declared_format: Some("wav".to_string()),
        declared_mime: Some("audio/wav".to_string()),
        agent_id: Some("agent-b1".to_string()),
        project_id: None,
        task_id: None,
    };

    let response = handle_asr_with(&dao, None, ctx().await, &meta, request)
        .await
        .expect("声明与字节不一致必须照常转写，不许拦");

    assert_eq!(dao.calls(), 1, "仍然要真的发给下游");
    assert_eq!(response.text, "转写成功");
    // 留痕字段反映的是**真实字节**，不是声明。
    // 前 8 字节是完整 EBML 头 `1a 45 df a3 9f 42 86 81`，再取 8 字节 "webm-opu"。
    assert_eq!(response.magic16, "1a45dfa39f4286817765626d2d6f7075");
    assert_eq!(response.bytes, webm_bytes.len());
}

// ==================== B1-6 五条错误路径（各自独立） ====================

/// B1-6 ①：空字节 ⇒ 400 `empty_audio`（**且一次都没调 DAO**）
#[tokio::test]
async fn b1_6_1_empty_audio_bytes_is_rejected() {
    let dao = CountingAsrDao::new("不该走到这里", vec![]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };
    let request = AsrRequest {
        audio_base64: base64_encode(b""),
        declared_format: None,
        declared_mime: None,
        // `agent_id` 必须给：校验顺序把它排在音频解码之前（契约层必填失败比
        // 音频格式错误更该早报），不给就会先撞 `missing_agent_id`，本用例
        // 测的 `empty_audio` / `malformed_audio_base64` 根本没机会出现。
        agent_id: Some("agent-b1".to_string()),
        project_id: None,
        task_id: None,
    };

    let error = handle_asr_with(&dao, None, ctx().await, &meta, request)
        .await
        .expect_err("空字节必须被拒");
    assert_eq!(kind_of(&error), Some("empty_audio"));
    assert_eq!(dao.calls(), 0, "空字节不许发请求");
}

/// B1-6 ②：空 text ⇒ **恰好 1 帧**终结帧、且一次请求都不发
///
/// # 这条用例上一版是假绿，必须说清楚
///
/// 上一版用 `StreamingTtsDao` 替身，替身在 `synthesize_stream` 里**自己链了一个**
/// `AudioChunk{ bytes: [], last: true }`。于是它断言的是「替身守不守契约」，而生产
/// 实现的真实路径是这样的：
///
/// ```text
/// provider/audio.rs:483-486   if text.trim().is_empty() { return Ok(stream::empty()) }  ← 零帧
/// adapter/audio.rs:406        终结帧唯一产出点，条件是 finish_reason == "stop"
/// ```
///
/// 空文本在 `:483` 就早退了，**永远走不到 `:406`** ⇒ 真实实现产的是**零帧**，
/// 契约要的是**只含终结帧（1 帧）**。删掉 `TtsDaoImpl::synthesize_stream` 里的空文本
/// 分支，本用例立刻变红（`collected.len()` 会是 0）—— 这才是可证伪。
///
/// # 为什么 transport 是「拒绝请求」型
///
/// 空文本**不该发任何请求**。用 `NoRequestTransport`（两个方法都 panic）后，
/// 「没发生请求」由**类型化的替身行为**证明，而不是靠断言返回值形状猜。
#[tokio::test]
async fn b1_6_2_empty_text_yields_only_terminal_frame() {
    // 必须走**真实实现**：替身替实现补齐契约正是上一版的假绿根因。
    let dao = TtsDaoImpl::new(test_provider_po(), Arc::new(NoRequestTransport));
    let frames = build_stream(&dao, ctx().await, "   ")
        .await
        .expect("空文本不是错误");

    let mut stream = std::pin::pin!(frames);
    let mut collected: Vec<TtsFrame> = Vec::new();
    while let Some(frame) = stream.next().await {
        collected.push(frame);
    }

    assert_eq!(
        collected.len(),
        1,
        "空文本必须恰好产出 1 帧终结帧（provider 层 O8 只给空流，终结帧由 DAO 补）"
    );
    assert!(collected[0].last, "唯一那帧必须是终结帧");
    assert_eq!(collected[0].audio, "", "终结帧的 audio 必须是空串");
    assert_eq!(collected[0].seq, 0, "终结帧序号从 0 起");
}

/// B1-6 ③：非法 base64 ⇒ 400 `malformed_audio_base64`（**一次都没调 DAO**）
#[tokio::test]
async fn b1_6_3_malformed_base64_is_rejected() {
    let dao = CountingAsrDao::new("不该走到这里", vec![]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };
    let request = AsrRequest {
        audio_base64: "这是中文不是base64!!!".to_string(),
        declared_format: None,
        declared_mime: None,
        // `agent_id` 必须给：校验顺序把它排在音频解码之前（契约层必填失败比
        // 音频格式错误更该早报），不给就会先撞 `missing_agent_id`，本用例
        // 测的 `empty_audio` / `malformed_audio_base64` 根本没机会出现。
        agent_id: Some("agent-b1".to_string()),
        project_id: None,
        task_id: None,
    };

    let error = handle_asr_with(&dao, None, ctx().await, &meta, request)
        .await
        .expect_err("非法 base64 必须被拒");
    assert_eq!(kind_of(&error), Some("malformed_audio_base64"));
    assert_eq!(dao.calls(), 0, "非法 base64 不许发请求");
}

/// B1-6 ④：未知 kind ⇒ 400 `unknown_control_frame`
#[test]
fn b1_6_4_unknown_control_kind_is_rejected() {
    let error =
        parse_frame(&serde_json::json!({"kind": "teleport"})).expect_err("未知 kind 必须被拒");
    assert_eq!(kind_of(&error), Some("unknown_control_frame"));
}

/// B1-6 ⑤：控制帧**多塞字段** ⇒ 400 `unexpected_control_frame_field`
///
/// 这条是 W8 的回归网：`{"kind":"barge_in","data_base64":"SUQz..."}` 必须被拒，
/// 证明**字节进不来**。如果哪天有人在 handler 里前置剥字段，这条立刻红。
#[test]
fn b1_6_5_extra_control_frame_field_is_rejected() {
    let error = parse_frame(&serde_json::json!({
        "kind": "barge_in",
        "data_base64": "SUQz"
    }))
    .expect_err("多塞字段必须被拒");
    assert_eq!(kind_of(&error), Some("unexpected_control_frame_field"));
    // 错误里要带被拒的键名，否则联调时不知道该改哪边
    let field = error.field.as_ref().expect("应当带 field");
    assert_eq!(
        field.get("name").and_then(|v| v.as_str()),
        Some("data_base64")
    );
}

/// B1-6 附加：缺 kind ⇒ `malformed_control_frame`（与「未知值」分开，处置方向不同）
#[test]
fn b1_6_6_missing_kind_is_malformed() {
    let error = parse_frame(&serde_json::json!({})).expect_err("缺 kind 必须被拒");
    assert_eq!(kind_of(&error), Some("malformed_control_frame"));
}

// ==================== 证伪装置：流式不许退化成聚合 ====================

/// 封住「trait 默认实现盲目通过」：真流式必须**不等整条流结束**就交出首块
///
/// # 这条用例的证伪能力是实测过的
///
/// 删掉 `TtsDaoImpl::synthesize_stream` 覆写（退回 trait 默认的「聚合后转流」）
/// ⇒ 本用例**打红**（聚合要 collect 整条流，而本替身的流永不结束 ⇒ 超时）。
/// 注入与复原都做过，见 execution_result。
///
/// ⚠️ 第一版装置（`send()` 直接 panic）**不构成证伪**：聚合版内部也走
/// `send_stream`（`audio.rs:554`），删掉覆写照样绿。这一格是靠实跑抓出来的。
#[tokio::test]
async fn synthesize_stream_does_not_fall_back_to_collect() {
    let provider = test_provider_po();
    // 真实形状的 SSE 报文：`decode_tts_line` 认 `output.audio.data`（base64）
    let transport: Arc<dyn AudioTransport> = Arc::new(SlowStreamTransport {
        first_chunk: b"data: {\"output\":{\"audio\":{\"data\":\"QUJD\"}}}\n".to_vec(),
    });
    let dao = TtsDaoImpl::new(provider, transport);

    let mut stream = dao
        .synthesize_stream(ctx().await, "任意文本")
        .await
        .expect("流式入口应当直接返回流");

    // 关键断言：**在流尚未结束**的前提下拿到首块。
    // 聚合实现会在这里超时（它要先 collect 完，而本流永不结束）。
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("首块必须不等整条流结束就到达——落到聚合实现会超时")
        .expect("至少一块")
        .expect("块不该是错误");

    assert_eq!(first.bytes, b"ABC", "真实音频块必须被解出来");
    assert!(!first.last);
}

// ============ 裁定 5：真 HTTP + 真 curl 验 SSE 防缓冲头 ============

/// 造一条流式块流（只用于让 SSE 响应成形，不参与断言）
fn stub_chunk_stream(blocks: &[Vec<u8>]) -> AudioChunkStream {
    let terminal_seq = blocks.len() as u32;
    let items: Vec<Result<AudioChunk>> = blocks
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            Ok(AudioChunk {
                bytes: bytes.clone(),
                seq: index as u32,
                last: false,
            })
        })
        .chain(std::iter::once(Ok(AudioChunk {
            bytes: Vec::new(),
            seq: terminal_seq,
            last: true,
        })))
        .collect();
    Box::pin(futures_util::stream::iter(items))
}

/// 裁定 5：**真起监听 + 真 curl**，验 `/api/v1/voice/tts/stream` 路径上的 SSE 防缓冲头
///
/// # 这条为什么必须是「真 curl」而不是推理
///
/// `sse_headers_middleware` 的生效条件是「响应头 `content-type` 含
/// `text/event-stream`」且「该响应落在被 `.layer()` 覆盖的路由集合内」。
/// 后者取决于 **axum 的 layer 注册顺序**（`router.rs:98` 的
/// `.nest("/api/v1", protected_routes(...))` 在 `:190` 的 `.layer(...)` 之前，
/// 因此 layer 覆盖已注册的整个集合）。这一条**只能实测**——按源码推一遍
/// 得出的「应该覆盖」正是任务书明令不许当作结论的东西。
///
/// # 复刻了什么、没复刻什么（**如实边界**）
///
/// 复刻：`/api/v1` → `/voice` 的**嵌套层级**、`sse_headers_middleware` 的
/// **layer 位置**（加在路由注册之后）、SSE 装配用的是生产函数
/// （`frames_stream` → `frame_to_event` → `into_sse`，一行替身都没有）。
///
/// 未复刻：handler 里的 `build_tts_dao`（要真 DAL + 真 provider，离线跑不起来），
/// 因此这条段路用的是「固定块流」而不是真下游音频。**它证明的是防缓冲头与 SSE
/// 装配在真实 HTTP 上的行为，不是「真 TTS 打通的端到端」**——后者本单不做。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sse_headers_reach_real_curl_on_voice_tts_stream_path() {
    use axum::Router;
    use axum::routing::get;

    // curl 不存在就明确失败，而不是静默跳过（跳过等于假绿）
    let curl_ok = std::process::Command::new("curl")
        .arg("--version")
        .output()
        .is_ok();
    assert!(curl_ok, "本用例依赖 curl 做真 HTTP 观测，环境里找不到 curl");

    let ctx = ctx().await;
    let blocks: Vec<Vec<u8>> = vec![b"ABC".to_vec()];

    // 与 create_router 同构：先注册路由（nest），后加 sse layer
    let app = Router::new()
        .nest(
            "/api/v1",
            Router::new().nest(
                "/voice",
                Router::new().route(
                    "/tts/stream",
                    get(move || {
                        let ctx = ctx.clone();
                        let blocks = blocks.clone();
                        async move {
                            // 生产装配：frames_stream -> frame_to_event -> into_sse
                            let frames =
                                super::tts_stream::frames_stream(ctx, stub_chunk_stream(&blocks));
                            super::tts_stream::into_sse(frames)
                        }
                    }),
                ),
            ),
        )
        .layer(axum::middleware::from_fn(
            crate::middleware::sse_headers_middleware,
        ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定随机端口");
    let addr = listener.local_addr().expect("取本地地址");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = format!("http://{addr}/api/v1/voice/tts/stream?text=hi");
    let url_for_curl = url.clone();
    // curl 是阻塞进程，放 blocking 线程池，别堵住 runtime
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("curl")
            .args(["-sS", "-N", "-i", "--max-time", "5", &url_for_curl])
            .output()
            .expect("执行 curl")
    })
    .await
    .expect("curl 线程不 panic");

    server.abort();

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    // 测试跑 -q 时也看得见，execution_result 直接贴这几行
    println!("===== curl -sS -N -i {url} =====");
    println!("{stdout}");
    println!("===== end curl =====");

    let lower = stdout.to_lowercase();
    assert!(
        lower.contains("content-type: text/event-stream"),
        "响应不是 SSE —— 这条路径没走到流式响应。实际响应：\n{stdout}"
    );
    assert!(
        lower.contains("x-accel-buffering: no"),
        "SSE 防缓冲头**没有**落到 /api/v1/voice/tts/stream 上（裁定 5 不成立）。实际响应：\n{stdout}"
    );
    assert!(
        lower.contains("cache-control: no-cache"),
        "SSE 响应缺少 cache-control: no-cache。实际响应：\n{stdout}"
    );
    // 顺带证明这条流真的是逐帧吐的（生产序列化器输出）
    assert!(
        stdout.contains(r#"data: {"audio":"QUJD","seq":0,"last":false}"#),
        "SSE 首帧不是生产序列化器的形状。实际响应：\n{stdout}"
    );
    assert!(
        stdout.contains(r#"data: {"audio":"","seq":1,"last":true}"#),
        "SSE 终结帧形状不对。实际响应：\n{stdout}"
    );
}

// ==================== B3 转写闭环 ====================
//
// 判据编号与任务书 B3-1 ~ B3-7 一一对应。
//
// # 这一批用例的共同前提
//
// 走的是**生产路径**：`handle_asr_with` → `ReflexAudioBridge::deliver_transcript`
// → `message_domain.delivery().send_to_agent` → 真写库。
// 断言一律落在**读库**上（`get_by_id` 逐字比对），不落在「调了某个方法」上：
// 「方法被调了」和「库里有那条消息」是两个事实，前者可以全绿而后者为空
// （`kn_01a26a271e307623a6e81e8467757189` 的 C1「替身替实现补行为」就是这一类）。
//
// # 全局单例纪律
//
// `AgentRuntimeStateManager::global()` 与 `ReflexHost::global()` 都是**进程级**
// 单例，用例之间共享。本批每条用例末尾都必须把它们恢复干净（`remove` / `stop`），
// 否则会串味到别人的用例里——这类串味最难查，因为失败点离污染点很远。

/// 给一条 ASR 请求：默认带 agent_id（B3 里 `agent_id` 是必填项）
fn asr_request(agent_id: Option<&str>, text: &str) -> AsrRequest {
    AsrRequest {
        audio_base64: base64_encode(text.as_bytes()),
        declared_format: Some("webm".to_string()),
        declared_mime: Some("audio/webm;codecs=opus".to_string()),
        agent_id: agent_id.map(str::to_string),
        project_id: None,
        task_id: None,
    }
}

/// 带通话上下文版本的 `asr_request`（C4-5 用：显式注入真实 project/task）
fn asr_request_with_context(
    agent_id: Option<&str>,
    text: &str,
    project_id: Option<&str>,
    task_id: Option<&str>,
) -> AsrRequest {
    AsrRequest {
        project_id: project_id.map(str::to_string),
        task_id: task_id.map(str::to_string),
        ..asr_request(agent_id, text)
    }
}

/// 造一个**真的能落库**的 bridge（语音会话开启；gateway 不参与转写路径）
fn enabled_bridge() -> Arc<ReflexAudioBridge> {
    let bridge = Arc::new(ReflexAudioBridge::new(Arc::new(SilentTtsDao)));
    bridge.set_enabled(true);
    bridge
}

/// 按收件人读该 Agent 名下的全部消息（本项目契约下语音消息不带 project/task）
async fn messages_to(ctx: &RequestContext, agent_id: &str) -> Vec<crate::models::message::Message> {
    use crate::service::dao::message::MessageQuery;
    crate::service::domain::message::domain()
        .management()
        .query(
            ctx.clone(),
            MessageQuery {
                to_id: Some(agent_id.to_string()),
                limit: None,
                ..Default::default()
            },
        )
        .await
        .expect("读库失败")
}

/// 把 runtime / reflex 两处全局状态清干净（每条用例末尾必调）
async fn reset_global_state(agent_id: &str, had_session: bool) {
    if had_session {
        crate::service::domain::runtime::soma_business::ReflexHost::global()
            .stop(agent_id)
            .await;
    }
    crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global().remove(agent_id);
}

// ==================== B3-1 ASR 成功 → 落库 ====================

/// B3-1：ASR 成功 ⇒ messages **新增恰好 1 条**、正文 == 转写文本
///
/// 断言形态是**读库**（`messages_to` 前后计数 + `get_by_id` 逐字比对），
/// 照 `reflex_audio_bridge_tests.rs` 的 W1 范式。
///
/// ⚠️ 用 `to_id` 而不是 `project_id` 计数：老调用方不带通话上下文 ⇒ 消息的两个
/// 上下文字段为 NULL（留在常规通路），`list_by_project_id` 在本路径上恒为空，
/// 拿它断言「新增 1 条」会恒假绿。
#[sqlx::test]
async fn b3_1_asr_success_lands_exactly_one_message(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    const AGENT: &str = "agent-b3-1";
    const TRANSCRIPT: &str = "帮我看一下这个报错。";

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new(TRANSCRIPT, vec!["帮我看一下这个报错。"]);
    let meta = ProviderMeta {
        id: "prov-asr".to_string(),
        model_name: "qwen-asr".to_string(),
    };

    let before = messages_to(&ctx, AGENT).await;
    assert!(before.is_empty(), "前置：该 Agent 名下应无消息");

    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request(Some(AGENT), "fake-audio-bytes"),
    )
    .await
    .expect("正常路径不该失败");

    // 读库断言
    let after = messages_to(&ctx, AGENT).await;
    assert_eq!(after.len(), before.len() + 1, "B3-1：必须新增恰好 1 条");
    let message_id = response
        .message_id
        .clone()
        .expect("B3-1：落库成功必须回 message_id");
    let stored = crate::service::domain::message::domain()
        .management()
        .get_by_id(ctx.clone(), &message_id)
        .await
        .expect("读库失败")
        .expect("消息必须存在");
    assert_eq!(
        stored.content(),
        TRANSCRIPT,
        "B3-1：正文必须逐字等于转写文本"
    );
    assert_eq!(response.text, TRANSCRIPT, "响应文本与落库正文同源");
    assert_eq!(
        after[0].id(),
        message_id.as_str(),
        "库里那条就是响应报的那条"
    );

    reset_global_state(AGENT, false).await;
}

// ==================== B3-2 空转写不落库 ====================

/// B3-2：空转写 ⇒ messages **零新增**、`injected=false`
///
/// **配对阳性对照**：同一用例里先跑一遍非空转写（B3-1 的同一条路径）证明
/// 「有话说时确实会新增」，再跑空转写证明「没说话时零新增」。
/// 只断言「零新增」而不配对照，等于没测——路径压根没跑通时它也是零新增
/// （`kn_01a260fb8cb47ce0b4ec78d63d1bc594` 的「未发生类断言必须配阳性对照」）。
#[sqlx::test]
async fn b3_2_empty_transcript_lands_nothing(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    const AGENT: &str = "agent-b3-2";

    let bridge = enabled_bridge();
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };

    // ---- 阳性对照：非空转写，必须新增 1 条 ----
    let loud = CountingAsrDao::new("有话说", vec!["有话说"]);
    let loud_response = handle_asr_with(
        &loud,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request(Some(AGENT), "bytes-1"),
    )
    .await
    .expect("非空转写不该失败");
    assert!(
        loud_response.message_id.is_some(),
        "对照：非空转写必须落库（否则下面的零新增是假绿）"
    );
    let after_loud = messages_to(&ctx, AGENT).await;
    assert_eq!(after_loud.len(), 1, "对照：库里应有 1 条");

    // ---- 被测：空转写，零新增 ----
    let silent = CountingAsrDao::new("", vec![]);
    let silent_response = handle_asr_with(
        &silent,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request(Some(AGENT), "bytes-2"),
    )
    .await
    .expect("空转写是「没说话」，不是错误");
    assert_eq!(silent_response.text, "", "转写结果如实返回空");
    assert_eq!(silent_response.message_id, None, "B3-2：空转写不许落库");
    assert!(!silent_response.injected, "B3-2：没落库就不可能是注入态");
    let after_silent = messages_to(&ctx, AGENT).await;
    assert_eq!(
        after_silent.len(),
        after_loud.len(),
        "B3-2：空转写后库里必须零新增（不是「新增一条空消息」）"
    );

    reset_global_state(AGENT, false).await;
}

// ==================== B3-3 / B3-7 注入判定 ====================

/// B3-3 分支一 + B3-7 反例二：**非 Reflex 模式** ⇒ 消息照落、`injected=false`
///
/// 这一条是「非 Reflex 只落不注入」的**直接证据**：库里确实多了 1 条，
/// 但 `injected` 是 `false`——落库与注入是两个独立事实，正是红线要求的分离。
#[sqlx::test]
async fn b3_3_standard_mode_lands_but_does_not_inject(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    const AGENT: &str = "agent-b3-3-standard";

    // 前置：Standard 模式（`get_mode` 对不存在的条目本就返 Standard，
    // 显式 remove 一次把可能的残留清掉，让「前置」是断言出来的而不是假设的）
    let manager = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
    manager.remove(AGENT);
    assert_eq!(
        manager.get_mode(AGENT),
        common::enums::AgentRuntimeMode::Standard,
        "前置：必须是 Standard 模式"
    );

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("标准态下的语音", vec!["标准态下的语音"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };

    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request(Some(AGENT), "bytes"),
    )
    .await
    .expect("非 Reflex 不是错误");

    // 落库了
    let after = messages_to(&ctx, AGENT).await;
    assert_eq!(after.len(), 1, "B3-3：非 Reflex 也要照落 message");
    assert_eq!(after[0].content(), "标准态下的语音");
    assert!(
        response.message_id.is_some(),
        "B3-3：message_id 必须如实返回"
    );
    // 但没注入
    assert!(
        !response.injected,
        "B3-3：Standard 模式必须 injected=false（只落不注入）"
    );

    reset_global_state(AGENT, false).await;
}

/// B3-3 分支二：**Reflex 模式 + 有绑定** ⇒ 落库且 `injected=true`
///
/// 没有这一条，上一条的 `false` 就可能是「判据永远 false」——两个分支必须各自独立。
#[sqlx::test]
async fn b3_3_reflex_mode_with_binding_injects(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    const AGENT: &str = "agent-b3-3-reflex";

    let manager = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
    manager.remove(AGENT);
    // 门 2：进 Reflex；门 3：非 Resting（`remove` 后 get_state 返 Idle）
    assert!(
        manager.enter_reflex(AGENT, Some("task-b3"), Some("proj-b3")),
        "前置：必须真的从 Standard 切到 Reflex"
    );
    assert_eq!(
        manager.get_mode(AGENT),
        common::enums::AgentRuntimeMode::Reflex
    );
    assert_ne!(
        manager.get_state(AGENT),
        common::enums::AgentRuntimeState::Resting,
        "前置：不能是 Resting"
    );
    // 门 4：绑定一个 reflex 上下文；门 5 要求消息显式携带同一对上下文
    // （下方 ASR 请求带 (proj-b3, task-b3)，未声明上下文不再命中专注）
    let host = crate::service::domain::runtime::soma_business::ReflexHost::global();
    let started = host.ensure_started_with(
        AGENT,
        Some(crate::pkg::reflex::ReflexContext::new(
            "proj-b3", "task-b3", "admin",
        )),
    );
    assert!(started, "前置：conversation 必须起得来");
    assert!(
        host.context(AGENT).is_some(),
        "前置：门 4 依赖的绑定上下文必须存在"
    );

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("反射态下的语音", vec!["反射态下的语音"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };

    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request_with_context(Some(AGENT), "bytes", Some("proj-b3"), Some("task-b3")),
    )
    .await
    .expect("Reflex 路径不该失败");

    let after = messages_to(&ctx, AGENT).await;
    assert_eq!(after.len(), 1, "reflex 态同样要落库");
    assert_eq!(after[0].project_id(), Some("proj-b3"));
    assert_eq!(after[0].task_id(), Some("task-b3"));
    assert!(response.message_id.is_some());
    assert!(
        response.injected,
        "B3-3：Reflex + 绑定 + 显式匹配上下文时 injected 必须为 true（否则判据恒假）"
    );

    reset_global_state(AGENT, true).await;
}

/// B3-7 反例一：**Resting 态** ⇒ 落库但 `injected=false`
///
/// 这张用例专门证明「不是只判 mode」：模式是 Reflex，但处于沉淀（Resting），
/// 若实现只判 `mode == Reflex`，这里会报 `true` —— 于是本用例变红。
#[sqlx::test]
async fn b3_7_resting_state_does_not_inject(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    const AGENT: &str = "agent-b3-7-resting";

    let manager = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
    manager.remove(AGENT);
    assert!(manager.enter_reflex(AGENT, Some("task-b3"), Some("proj-b3")));
    assert_eq!(
        manager.get_mode(AGENT),
        common::enums::AgentRuntimeMode::Reflex,
        "前提：模式**是** Reflex（否则测的不是「只判 mode」的漏洞）"
    );
    // 同步把绑定备好：这样若实现漏判 Resting，其余四门都齐，`injected` 会假阳
    let host = crate::service::domain::runtime::soma_business::ReflexHost::global();
    assert!(host.ensure_started_with(
        AGENT,
        Some(crate::pkg::reflex::ReflexContext::new(
            "proj-b3", "task-b3", "admin",
        )),
    ));
    // 门 3：置 Resting
    manager.set_resting(AGENT);
    assert_eq!(
        manager.get_state(AGENT),
        common::enums::AgentRuntimeState::Resting,
        "前置：必须真的进 Resting"
    );

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("沉淀态下的语音", vec!["沉淀态下的语音"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };
    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request(Some(AGENT), "bytes"),
    )
    .await
    .expect("Resting 不是错误");

    let after = messages_to(&ctx, AGENT).await;
    assert_eq!(after.len(), 1, "B3-7：Resting 也要照落 message");
    assert!(
        !response.injected,
        "B3-7：Resting 态必须 injected=false —— 报 true 说明实现只判了 mode"
    );

    reset_global_state(AGENT, true).await;
}

/// B3-7 反例二：**无 Reflex 绑定** ⇒ 落库但 `injected=false`
///
/// 与上一条互补：模式 Reflex、非 Resting，但 `ReflexHost::global().context(id)`
/// 为 `None`（门 4 缺）。只判 mode 的实现同样会在这里假阳。
#[sqlx::test]
async fn b3_7_missing_binding_does_not_inject(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    const AGENT: &str = "agent-b3-7-nobind";

    let manager = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
    manager.remove(AGENT);
    assert!(manager.enter_reflex(AGENT, Some("task-b3"), Some("proj-b3")));
    assert_eq!(
        manager.get_mode(AGENT),
        common::enums::AgentRuntimeMode::Reflex
    );
    assert_ne!(
        manager.get_state(AGENT),
        common::enums::AgentRuntimeState::Resting,
        "前提：不是 Resting（这样失败只能归因于门 4）"
    );
    // 门 4 缺失：**不** ensure_started_with
    let host = crate::service::domain::runtime::soma_business::ReflexHost::global();
    // 先确保它真的没有（若同名 agent 残留过，本用例的判据就不成立了）
    if host.context(AGENT).is_some() {
        host.stop(AGENT).await;
    }
    assert!(
        host.context(AGENT).is_none(),
        "前置：必须没有绑定上下文（门 4 缺）"
    );

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("无绑定下的语音", vec!["无绑定下的语音"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };
    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request(Some(AGENT), "bytes"),
    )
    .await
    .expect("无绑定不是错误");

    let after = messages_to(&ctx, AGENT).await;
    assert_eq!(after.len(), 1, "B3-7：无绑定也要照落 message");
    assert!(
        !response.injected,
        "B3-7：无绑定必须 injected=false —— 报 true 说明没判门 4"
    );

    reset_global_state(AGENT, false).await;
}

/// B3 补充：**请求上下文没有 user_id** ⇒ 转写照常返回、但**不落库**
///
/// # 为什么要单独钉住
///
/// `from_id` 是「真实说话人」。`ctx.user_id()` 来自 `X-User-Id` 头（`from_headers`
/// 只在该头存在时才填；无 JWT 的直连请求可以为空）。此时宁可**不落**，也不冒充
/// `System` 或空串——红线条 1「消息是唯一事实源」说的是**正文可信**，主语同样
/// 不能编。
///
/// ⚠️ 这条行为有一个**生产含义**必须一并登记：若某部署形态的客户端不带
/// `X-User-Id`，语音转写会「只转不落」，表现为 `message_id=None` / `injected=false`
/// 而 HTTP 仍 200。这不是 bug 而是本单的显式选择，但必须让运维能从响应字段
/// 一眼看出，而不是以为链路断了。
#[sqlx::test]
async fn b3_1_no_sender_lands_nothing(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    const AGENT: &str = "agent-b3-nosender";

    // 无 user_id 的上下文（`new_system()` 不带任何用户身份）
    let senderless = RequestContext::new_system();
    assert!(
        senderless.user_id().is_none(),
        "前置：本上下文必须真的没有 user_id，否则本用例测不到目标分支"
    );

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("没有主语的一句话", vec!["没有主语的一句话"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };

    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        senderless,
        &meta,
        asr_request(Some(AGENT), "bytes"),
    )
    .await
    .expect("没有发送人不是错误：转写仍然有价值");

    assert_eq!(response.text, "没有主语的一句话", "转写结果照常返回");
    assert_eq!(
        response.message_id, None,
        "没有发送人时必须不落库（不冒充 System）"
    );
    assert!(!response.injected, "没落库就不可能是注入态");
    let after = messages_to(&ctx, AGENT).await;
    assert!(after.is_empty(), "库中必须零新增");

    reset_global_state(AGENT, false).await;
}

// ==================== B3-6 缺 agent_id ====================

/// B3-6：缺 `agent_id` ⇒ `kind_error("missing_agent_id")`，判别值可读
///
/// 三件事一起断言：
/// 1. 走的是 `kind_error` 形状（`field.extra["kind"]` 可读），**不是** axum 默认的
///    反序列化错误——那形状读不出判别值；
/// 2. `null` / 空串 / 纯空白三种「等于没给」的形态都被同一条判据挡住；
/// 3. 挡在**音频解码之前**（`dao.calls() == 0`）：契约层必填项比音频格式错更该早报。
#[tokio::test]
async fn b3_6_missing_agent_id_is_kind_error() {
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };
    let bridge = enabled_bridge();

    for (label, agent_id) in [
        ("缺字段", None),
        ("空串", Some("")),
        ("纯空白", Some("   ")),
    ] {
        let dao = CountingAsrDao::new("不该走到这里", vec![]);
        let error = handle_asr_with(
            &dao,
            Some(bridge.as_ref()),
            ctx().await,
            &meta,
            asr_request(agent_id, "bytes"),
        )
        .await
        .expect_err("缺 agent_id 必须被拒");
        assert_eq!(
            kind_of(&error),
            Some("missing_agent_id"),
            "{label}：判别值必须是 missing_agent_id（读不到就是错误形状破了）"
        );
        assert_eq!(
            dao.calls(),
            0,
            "{label}：契约层必填项必须挡在解码/发请求之前"
        );
    }
}

// ==================== 判据源唯一性 ====================

/// 五门判据的**真值表**：四种全局状态下 `reflex_shortcut_eligible` 的返回值
///
/// ⚠️ 这条测的是 dal 侧那个函数的**行为**，不是「两处实现是否一致」——
/// 单源是**结构性事实**（handler 直接调这个函数，见 `asr.rs::deliver_transcript_message`），
/// 由代码引用本身保证，不该用一条行为测试假装证明它。这里只钉住「哪四门组合
/// 才会放行」，将来谁把某门删掉，对应行会红。
#[tokio::test]
async fn b3_7_dal_gate_truth_table_over_four_states() {
    let manager = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
    let host = crate::service::domain::runtime::soma_business::ReflexHost::global();
    const AGENT: &str = "agent-b3-parity";
    manager.remove(AGENT);

    // 状态矩阵：Standard / Reflex 无绑定 / Reflex+绑定 / Reflex+绑定+Resting
    let cases: [(bool, bool, bool); 4] = [
        (false, false, false), // Standard
        (true, false, false),  // Reflex 无绑定
        (true, true, false),   // Reflex + 绑定
        (true, true, true),    // Reflex + 绑定 + Resting
    ];
    for (reflex, bind, resting) in cases {
        manager.remove(AGENT);
        if host.context(AGENT).is_some() {
            host.stop(AGENT).await;
        }
        if reflex {
            assert!(manager.enter_reflex(AGENT, Some("task-b3"), Some("proj-b3")));
        }
        if bind {
            assert!(host.ensure_started_with(
                AGENT,
                Some(crate::pkg::reflex::ReflexContext::new(
                    "proj-b3", "task-b3", "admin",
                )),
            ));
        }
        if resting {
            manager.set_resting(AGENT);
        }
        let expected = reflex && bind && !resting;
        assert_eq!(
            crate::service::dal::message::reflex_shortcut_eligible(
                AGENT,
                Some("proj-b3"),
                Some("task-b3"),
            ),
            expected,
            "reflex={reflex} bind={bind} resting={resting}：带匹配上下文的五门判定与期望不符"
        );
        // 未声明上下文的消息不进专注（留在常规通路），与状态组合无关
        assert!(
            !crate::service::dal::message::reflex_shortcut_eligible(AGENT, None, None),
            "reflex={reflex} bind={bind} resting={resting}：无上下文不得注入专注"
        );
    }

    reset_global_state(AGENT, true).await;
}

// ==================== 辅助 ====================

/// 极简 TTS 替身：`synthesize` 立刻返回空块序列（不参与控制帧计数）
struct SilentTtsDao;

#[async_trait]
impl TtsDao for SilentTtsDao {
    async fn synthesize(&self, _ctx: RequestContext, _text: &str) -> Result<Vec<AudioChunk>> {
        Ok(Vec::new())
    }
}

/// 造一个可用于本模块用例的 `RequestContext`
///
/// ⚠️ 必须先 `init_for_test()`：`ctx().await` 读全局 Storage，
/// 未初始化时 panic 在 `src/pkg/storage/mod.rs:188`。这是本仓既有约定，
/// **不是本模块的特殊要求**。
async fn ctx() -> RequestContext {
    crate::pkg::storage::test_support::init_for_test().await;
    RequestContext::new_system()
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn base64_decode(text: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .expect("合法 base64")
}

/// 从 Error 的 `field.kind` 取判别值（仓内错误分型的统一读法）
fn kind_of(error: &Error) -> Option<&str> {
    error
        .field
        .as_ref()
        .and_then(|field| field.get("kind"))
        .and_then(|value| value.as_str())
}

/// 造一个最小可用的 `ModelProviderPo`
///
/// 用 `new()` 而不是 `default()`：该 PO 无 `Default` 实现，且 `new` 会填好
/// `created_at` / `status` 等本路径无关但结构体必需的字段。
/// `provider_type` 取 `Qwen`：TTS 协议实现按厂商分发，Qwen 走 DashScope 原生分支。
fn test_provider_po() -> crate::models::model_provider::ModelProviderPo {
    use common::enums::{ModelCapability, ProviderType};
    let mut po = crate::models::model_provider::ModelProviderPo::new(
        "test-tts".to_string(),
        ProviderType::Qwen,
        ModelCapability::Tts,
        "cosyvoice-v2".to_string(),
        "sk-test".to_string(),
        Some("https://example.invalid".to_string()),
        None,
        "test".to_string(),
    );
    // `config.voice` 是 TTS 报文的必填项（缺它就 ConfigInvalid/missing_voice，
    // **在走到 transport 之前**就失败——那是 O7 判据的事，不是本用例要测的）。
    // 本用例要证的只有一件事：流式入口没有落到「聚合后转流」的默认实现。
    po.config = r#"{"voice":"longanhuan_v3.6"}"#.to_string();
    po
}

// ==================== C4 通话上下文接线 ====================

/// 启用全局 storage（幂等）
///
/// # 为什么 C4 用例必须显式调用
///
/// `start_call` / `end_call` 会经 `ReflexHost::ensure_started_with` 读全局
/// `storage::get()`；该单例未初始化时直接 panic（`storage/mod.rs:188`）。
/// 全量跑时它被别的用例顺手初始化了 —— 于是**单独跑就 panic、全量跑就绿**，
/// 这类顺序依赖会让用例在 `cargo test 某个名字` 时给出假信号。C4 涉及全局
/// 会话状态，每条用例自己把前置钉死，不靠他人。`init_for_test` 内部持锁 + 判空，
/// 幂等安全。
async fn init_global_storage() {
    crate::pkg::storage::test_support::init_for_test().await;
}

/// 建一条真实 agent 行（`enter_reflex_impl` 首行 `ensure_agent_exists` 会查它）
async fn seed_agent(ctx: &RequestContext, name: &str) -> String {
    let po = crate::models::agent::AgentPo::new(
        name.to_string(),
        vec!["worker".to_string()],
        String::new(),
        Vec::new(),
        String::new(),
        "provider-test".to_string(),
        ctx.user_id()
            .cloned()
            .unwrap_or_else(|| "admin".to_string()),
    );
    let agent = crate::models::agent::Agent::from_po(po);
    let id = agent.po.id.clone();
    crate::service::dal::agent::dal()
        .create(ctx.clone(), &agent)
        .await
        .expect("seed agent");
    id
}

/// 数某个项目下**未取消**的任务条数（C4-3 的计数器）
///
/// 只数 Pending/InProgress/PendingReview：被补偿取消掉的任务（`Cancelled`）
/// 不算「一次成功拨号建出来的任务」，但它确实在库里（软删留痕），所以不能用
/// 「不带状态过滤的 count」当判据。
async fn live_task_count(ctx: &RequestContext, project_id: &str) -> usize {
    use crate::service::dao::task::TaskQuery;
    use common::enums::TaskStatus;
    let mut query = TaskQuery {
        project_id: Some(project_id.to_string()),
        ..Default::default()
    };
    query.status_in = Some(vec![
        TaskStatus::Pending,
        TaskStatus::InProgress,
        TaskStatus::PendingReview,
    ]);
    // count 没有 pagination 需求，但 query 会带上默认值；这里只为拿 total
    crate::service::dal::task::dal()
        .query(ctx.clone(), query)
        .await
        .expect("数任务失败")
        .total
}

/// C4-1 + C4-2：两次拨号（中间挂断）→ **同一个** project_id、**两个不同** task_id
///
/// # 为什么中间必须挂断
///
/// `enter_reflex_impl` 在「已在 Reflex + 显式不同任务」时返回 `SwitchRequired`
/// （不静默重绑，C4-4 守这条）。所以「连按两次拨号」在协议上**必然**第二次拿冲突
/// ——那不是缺陷，是「不替用户关掉正在跑的通话」这条红线的直接后果。
/// 真实的两次通话之间一定有一次挂断，本用例按真实时序走。
#[sqlx::test]
async fn c4_1_c4_2_two_calls_share_project_but_own_tasks(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-c4-1").await;

    // 第一通
    let first = super::call::start_call(&ctx, &agent_id, "第一通")
        .await
        .expect("第一次拨号应成功");
    assert_eq!(first.call_id, first.task_id, "call_id 就是通话任务 ID");
    assert_eq!(
        super::call::end_call(&ctx, &agent_id).await.unwrap().mode,
        "standard",
        "挂断后应回到 standard"
    );

    // 第二通
    let second = super::call::start_call(&ctx, &agent_id, "第二通")
        .await
        .expect("挂断后再拨号应成功");
    assert_eq!(
        super::call::end_call(&ctx, &agent_id).await.unwrap().mode,
        "standard"
    );

    // C4-1：同一个 Reflex 项目（`ensure_reflex_project` 按 (用户, Agent) 幂等）
    assert_eq!(
        first.project_id, second.project_id,
        "C4-1：两次拨号必须复用同一个 Reflex 项目"
    );
    // C4-2：任务每次都是新的
    assert_ne!(
        first.task_id, second.task_id,
        "C4-2：两次拨号必须是两个不同的通话任务"
    );

    // 两条任务都真实存在于该项目下（不是只返了 id）
    let projects = crate::service::dal::project::dal()
        .list_by_root_user(ctx.clone(), "admin", Some(200))
        .await
        .expect("读项目失败");
    let reflex_project = projects
        .iter()
        .find(|p| p.po.id == first.project_id)
        .expect("Reflex 项目必须真实落库");
    assert_eq!(
        reflex_project.po.name,
        common::constants::reflex::reflex_project_name(&agent_id),
        "项目名必须是 `Reflex · {{agent_id}}`"
    );
    // 项目类型由持久化列 kind 决定；tags 回归纯用户标签，不再承担类型判据
    assert_eq!(
        reflex_project.po.kind,
        common::enums::ProjectKind::Reflex,
        "项目类型必须为 Reflex（scheduler 停滞巡检豁免的判据）"
    );
    assert!(
        reflex_project.po.get_tags().is_empty(),
        "反射项目创建不应写入 reflex 标签，实际 tags: {}",
        reflex_project.po.tags
    );
}

/// C4-3：**一次拨号恰好新增 1 条任务，不是 2 条**
///
/// 守的是「只传 project 不传 task → `enter_reflex_impl` 走 `bind_reflex_context`
/// 再建一个宿主任务」这条陷阱：显式成对传是唯一正确写法，半绑定会变成两条。
#[sqlx::test]
async fn c4_3_one_dial_creates_exactly_one_task(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-c4-3").await;

    let started = super::call::start_call(&ctx, &agent_id, "只该建一条")
        .await
        .expect("拨号应成功");

    let count = live_task_count(&ctx, &started.project_id).await;
    assert_eq!(
        count, 1,
        "C4-3：一次拨号必须恰好 1 条任务（2 条 = 半绑定又建了宿主任务）"
    );
    // 那条任务就是返回的 task_id（不是别的宿主任务）
    let task = crate::service::dal::task::dal()
        .find_by_id(ctx.clone(), &started.task_id)
        .await
        .expect("读任务失败")
        .expect("任务必须真实落库");
    assert_eq!(
        task.po.project_id.as_deref(),
        Some(started.project_id.as_str())
    );
    assert_eq!(task.po.title, "只该建一条");
    assert_eq!(task.po.assignee_id, agent_id);
    assert!(
        task.po
            .tags
            .contains(common::constants::reflex::REFLEX_PROJECT_TAG),
        "通话任务必须带 reflex tag，实际: {}",
        task.po.tags
    );

    super::call::end_call(&ctx, &agent_id).await.unwrap();
}

/// C4-4：撞 `SwitchRequired` → **原样返冲突**且**状态零变更**
///
/// 缺陷注入判据：把 `start_call` 里的冲突分支改成「静默重绑」（直接调
/// `enter_reflex` 忽略 outcome，或先 exit 再 enter），本条必红 —— 因为
/// ① 返回值不再是 `switch_required`；② 会话绑定会被换成新任务。
#[sqlx::test]
async fn c4_4_switch_required_returns_conflict_and_changes_nothing(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::service::domain::runtime::soma_business::ReflexHost;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-c4-4").await;

    // 前置：该 Agent 已在 Reflex，且绑定在一通「别人正在跑的通话」上
    let manager = AgentRuntimeStateManager::global();
    manager.remove(&agent_id);
    assert!(manager.enter_reflex(&agent_id, Some("task-busy"), Some("proj-busy")));
    let host = ReflexHost::global();
    assert!(host.ensure_started_with(
        &agent_id,
        Some(ReflexContext::new("proj-busy", "task-busy", "admin")),
    ));

    let before_binding = host.context(&agent_id).expect("前置：必须有绑定");
    let before_mode = manager.get_mode(&agent_id);

    // 拨号：必然撞冲突（目标任务是新的）
    let error = super::call::start_call(&ctx, &agent_id, "打扰")
        .await
        .expect_err("已被占用时必须返冲突，不许静默重绑");

    // ① 原样返冲突：409 + kind 判别值 + 两对 id 都在
    assert_eq!(
        error.code_enum(),
        ErrorCode::Conflict,
        "C4-4：必须是 409 冲突，不是 400/500"
    );
    assert_eq!(kind_of(&error), Some("switch_required"));
    let field = error.field.as_ref().expect("冲突必须带 field");
    let conflict = field.get("conflict").expect("必须回显旧会话现场");
    let bound_project = conflict
        .get("bound_project_id")
        .and_then(|v| v.as_str())
        .expect("必须带 bound_project_id");
    let target_task = conflict
        .get("target_task_id")
        .and_then(|v| v.as_str())
        .expect("必须带 target_task_id");
    assert_eq!(bound_project, "proj-busy", "回显的必须是**当前**绑定的项目");
    assert_ne!(target_task, "task-busy", "目标必须是新任务");

    // ② 状态零变更：绑定与模式都还是原来那对
    let after_binding = host.context(&agent_id).expect("冲突后绑定必须还在");
    assert_eq!(
        (
            after_binding.project_id.as_str(),
            after_binding.task_id.as_str()
        ),
        (
            before_binding.project_id.as_str(),
            before_binding.task_id.as_str()
        ),
        "C4-4：冲突时**不许**重绑（红线 2）"
    );
    assert_eq!(
        manager.get_mode(&agent_id),
        before_mode,
        "C4-4：冲突时不许改运行模式状态位"
    );

    // ③ 刚建出来的那个任务已被补偿取消（否则项目里挂一条从未通话的记录）
    let live = live_task_count(&ctx, &after_binding.project_id).await;
    assert_eq!(
        live, 0,
        "C4-4：拨号未成功，刚建的任务必须被取消（不计入存活任务）"
    );

    reset_global_state(&agent_id, true).await;
}

/// C4-5：`asr.rs` 两处 context 入参**逐位同源**
///
/// # 判据构造
///
/// 会话绑定在 `(proj-other, task-other)`，请求体带 `(proj-call, task-call)`：
///
/// - 落库侧：消息必须落在 `proj-call/task-call`（可读库直证）。
/// - 判定侧：显式上下文与当前绑定不匹配 ⇒ `injected=false`。
///
/// 新精确判据下「未声明上下文」也不命中专注，因此本反例与正例
/// （`c4_5_matching_context_injects`）配对：正例能抓判定侧误用 `None, None`。
/// 本条钉住「不匹配上下文照常落库但不注入专注」。
#[sqlx::test]
async fn c4_5_delivery_and_eligible_share_the_same_context(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::service::domain::runtime::soma_business::ReflexHost;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    const AGENT: &str = "agent-c4-5";

    // 前置：Reflex + 绑定在**另一对**上下文上
    let manager = AgentRuntimeStateManager::global();
    manager.remove(AGENT);
    assert!(manager.enter_reflex(AGENT, Some("task-other"), Some("proj-other")));
    assert!(ReflexHost::global().ensure_started_with(
        AGENT,
        Some(ReflexContext::new("proj-other", "task-other", "admin")),
    ));

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("这次通话的语音", vec!["这次通话的语音"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };

    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request_with_context(Some(AGENT), "bytes", Some("proj-call"), Some("task-call")),
    )
    .await
    .expect("带上下文不该失败");

    // 落库侧：消息真的挂到通话任务上
    let landed = messages_to(&ctx, AGENT).await;
    assert_eq!(landed.len(), 1, "必须恰好落 1 条");
    assert_eq!(
        landed[0].project_id(),
        Some("proj-call"),
        "C4-5：消息必须落在请求体给的项目上"
    );
    assert_eq!(
        landed[0].task_id(),
        Some("task-call"),
        "C4-5：消息必须落在请求体给的任务上"
    );

    // 判定侧：同一对值送给 eligible ⇒ 与当前绑定不匹配 ⇒ false，留在常规通路
    assert!(
        !response.injected,
        "C4-5：上下文与绑定不匹配时 injected 必须是 false（不得进专注会话）"
    );

    reset_global_state(AGENT, true).await;
}

/// C4-5 正例：绑定与请求体**同一对**上下文 ⇒ `injected=true`
///
/// 与上一条配对：只有反例会让「恒 false」冒充同源。这条证明判据在匹配时确实为真。
#[sqlx::test]
async fn c4_5_matching_context_injects(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::service::domain::runtime::soma_business::ReflexHost;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    const AGENT: &str = "agent-c4-5-pos";

    let manager = AgentRuntimeStateManager::global();
    manager.remove(AGENT);
    assert!(manager.enter_reflex(AGENT, Some("task-call"), Some("proj-call")));
    assert!(ReflexHost::global().ensure_started_with(
        AGENT,
        Some(ReflexContext::new("proj-call", "task-call", "admin")),
    ));

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("同上下文的语音", vec!["同上下文的语音"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };

    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request_with_context(Some(AGENT), "bytes", Some("proj-call"), Some("task-call")),
    )
    .await
    .expect("不该失败");

    assert!(
        response.injected,
        "C4-5 正例：消息上下文与绑定一致时必须 injected=true"
    );
    let landed = messages_to(&ctx, AGENT).await;
    assert_eq!(landed[0].project_id(), Some("proj-call"));
    assert_eq!(landed[0].task_id(), Some("task-call"));

    reset_global_state(AGENT, true).await;
}

/// C4-6：不传 project/task 的老调用方 ⇒ 消息落库为 NULL 上下文，但不进专注通路
///
/// 显式回归断言：`project_id` / `task_id` 双 `None` ⇒ 消息照常落库、两字段为 NULL；
/// 专注只处理显式匹配绑定的上下文，因此 `injected=false`（消息留在常规通路）。
#[sqlx::test]
async fn c4_6_legacy_caller_without_context_stays_out_of_reflex(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::service::domain::runtime::soma_business::ReflexHost;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    const AGENT: &str = "agent-c4-6";

    // 前置：Reflex + 绑定（但老调用方不带上下文，不得命中专注）
    let manager = AgentRuntimeStateManager::global();
    manager.remove(AGENT);
    assert!(manager.enter_reflex(AGENT, Some("task-legacy"), Some("proj-legacy")));
    assert!(ReflexHost::global().ensure_started_with(
        AGENT,
        Some(ReflexContext::new("proj-legacy", "task-legacy", "admin")),
    ));

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("老调用方的语音", vec!["老调用方的语音"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };

    // 用**不带上下文**的原始构造（`asr_request` 两字段恒为 None）
    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request(Some(AGENT), "bytes"),
    )
    .await
    .expect("老调用方不该失败");

    let landed = messages_to(&ctx, AGENT).await;
    assert_eq!(landed.len(), 1, "C4-6：老调用方照旧落 1 条");
    assert_eq!(
        landed[0].project_id(),
        None,
        "C4-6：不传就没有项目上下文（不是被塞了默认值）"
    );
    assert_eq!(landed[0].task_id(), None, "C4-6：不传就没有任务上下文");
    assert!(
        !response.injected,
        "C4-6：无上下文消息不得注入专注（留在常规通路），专注只处理显式匹配上下文"
    );

    reset_global_state(AGENT, true).await;
}

/// C4-6 补：**半绑定按未指定处理**（只传 project、不传 task）
///
/// 半绑定若被当成真上下文，消息会落到「有项目没任务」的悬空上下文里（且也不匹配
/// 完整绑定）；两条路都不该发生。判据：落库侧两个字段**同时**为 None 且不注入专注。
#[sqlx::test]
async fn c4_6_half_binding_is_treated_as_absent(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    const AGENT: &str = "agent-c4-6-half";

    crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global().remove(AGENT);

    let bridge = enabled_bridge();
    let dao = CountingAsrDao::new("半绑定的语音", vec!["半绑定的语音"]);
    let meta = ProviderMeta {
        id: "p".to_string(),
        model_name: "m".to_string(),
    };

    let response = handle_asr_with(
        &dao,
        Some(bridge.as_ref()),
        ctx.clone(),
        &meta,
        asr_request_with_context(Some(AGENT), "bytes", Some("proj-only"), None),
    )
    .await
    .expect("半绑定不该失败");

    let landed = messages_to(&ctx, AGENT).await;
    assert_eq!(landed.len(), 1);
    assert_eq!(
        landed[0].project_id(),
        None,
        "半绑定必须按「未指定」处理：不许只落 project"
    );
    assert_eq!(landed[0].task_id(), None);
    assert!(!response.injected, "非 Reflex 态下不注入");

    reset_global_state(AGENT, false).await;
}

/// C4 路由已挂载（真构造冒烟，判据「非 404」同 B1-1）
#[tokio::test]
async fn c4_routes_are_registered_and_match() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    // 源码层：两条路径都挂在 voice_routes 里
    let router_src = include_str!("../../router.rs");
    for (path, verb) in [("\"/call/start\"", "post"), ("\"/call/end\"", "post")] {
        let needle = format!(".route({path}, {verb}(");
        assert!(router_src.contains(&needle), "缺少路由 {needle}");
    }

    // 真构造：没有 JWT / RequestContext 中间件 ⇒ handler 抽取失败返 4xx/5xx，
    // 那正是「路由命中」，404 才是没挂上
    let app = crate::router::voice_routes();
    for uri in ["/call/start", "/call/end"] {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = app
            .clone()
            .oneshot(request)
            .await
            .expect("请求不该炸在传输层");
        assert_ne!(
            response.status(),
            StatusCode::NOT_FOUND,
            "POST {uri} 返回 404 —— 路由没挂上"
        );
    }
}

// ==================== F2：WS 断开清 reflex（on_closed）+ 409 可判别 ====================

/// 把 `CallWsPipe` 装好（voice_id = task_id）并返回管道
fn f2_pipe(
    ctx: &RequestContext,
    agent_id: &str,
    voice_id: &str,
) -> (
    super::call_session::CallWsPipe,
    tokio::sync::mpsc::Receiver<crate::service::domain::runtime::soma_business::voice::VoiceInput>,
) {
    use crate::service::domain::runtime::soma_business::voice::{
        DEFAULT_ASR_TIMEOUT_MS, VoiceEarSlot,
    };
    let dao = Arc::new(CountingAsrDao::new("不会走到转写", vec!["不会走到转写"]));
    let (slot, handle) = VoiceEarSlot::new(
        voice_id.to_string(),
        ctx.clone(),
        dao,
        std::time::Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        8,
    );
    let rx = slot.take_receiver().expect("读端只取一次");
    let pipe = super::call_session::CallWsPipe::new(
        ctx.clone(),
        agent_id.to_string(),
        handle,
        None,
        Arc::new(|| 0),
    );
    (pipe, rx)
}

/// F2-1：WS 断开（on_closed）→ 本次通话仍是当前锚 ⇒ reflex 退出
#[sqlx::test]
async fn f2_1_ws_close_exits_reflex_when_call_still_current(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::pkg::ws::WsServerHandler;
    use crate::service::domain::runtime::soma_business::ReflexHost;
    use common::enums::AgentRuntimeMode;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-f2-1").await;
    let manager = AgentRuntimeStateManager::global();
    manager.remove(&agent_id);
    let host = ReflexHost::global();

    assert!(manager.enter_reflex(&agent_id, Some("task-f2-1"), Some("proj-f2-1")));
    assert!(host.ensure_started_with(
        &agent_id,
        Some(ReflexContext::new("proj-f2-1", "task-f2-1", "admin")),
    ));
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Reflex);

    // 无在途槽位（probe 返 None）⇒ 本次通话仍是当前锚（残留 reflex 该清）
    let (pipe, _rx) = f2_pipe(&ctx, &agent_id, "task-f2-1");
    let pipe = pipe.with_current_voice_probe(Arc::new(|_| None));
    pipe.on_closed().await;

    assert_eq!(
        manager.get_mode(&agent_id),
        AgentRuntimeMode::Standard,
        "WS 断开后必须退出 reflex（否则徽标仍是专注模式 + 再拨号 409）"
    );
    assert!(
        host.context(&agent_id).is_none(),
        "退出后 ReflexContext 绑定必须清空"
    );
    manager.remove(&agent_id);
}

/// F2-2：旧通话被新通话顶替 ⇒ 旧连接 on_closed 不得清新通话的 reflex
#[sqlx::test]
async fn f2_2_superseded_close_does_not_clear_new_call_reflex(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::pkg::ws::WsServerHandler;
    use crate::service::domain::runtime::soma_business::ReflexHost;
    use common::enums::AgentRuntimeMode;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-f2-2").await;
    let manager = AgentRuntimeStateManager::global();
    manager.remove(&agent_id);
    let host = ReflexHost::global();

    // 当前 reflex 绑的是**新**通话 task-f2-new
    assert!(manager.enter_reflex(&agent_id, Some("task-f2-new"), Some("proj-f2-2")));
    assert!(host.ensure_started_with(
        &agent_id,
        Some(ReflexContext::new("proj-f2-2", "task-f2-new", "admin")),
    ));

    // 旧连接（voice_id = task-f2-old）断开，probe 说当前在途是新通话
    let (pipe, _rx) = f2_pipe(&ctx, &agent_id, "task-f2-old");
    let pipe = pipe.with_current_voice_probe(Arc::new(|_| Some("task-f2-new".to_string())));
    pipe.on_closed().await;

    assert_eq!(
        manager.get_mode(&agent_id),
        AgentRuntimeMode::Reflex,
        "新通话的 reflex 不得被旧连接的 on_closed 清掉"
    );
    let binding = host.context(&agent_id).expect("新通话绑定必须仍在");
    assert_eq!(binding.task_id, "task-f2-new");
    manager.remove(&agent_id);
}

/// F2-3：on_closed 幂等 —— 第二次直接 return（probe 只被问一次）
#[sqlx::test]
async fn f2_3_on_closed_is_idempotent_second_call_is_noop(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::pkg::ws::WsServerHandler;
    use crate::service::domain::runtime::soma_business::ReflexHost;
    use common::enums::AgentRuntimeMode;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-f2-3").await;
    let manager = AgentRuntimeStateManager::global();
    manager.remove(&agent_id);
    let host = ReflexHost::global();
    assert!(manager.enter_reflex(&agent_id, Some("task-f2-3"), Some("proj-f2-3")));
    assert!(host.ensure_started_with(
        &agent_id,
        Some(ReflexContext::new("proj-f2-3", "task-f2-3", "admin")),
    ));

    let probes = Arc::new(AtomicUsize::new(0));
    let counter = probes.clone();
    let (pipe, _rx) = f2_pipe(&ctx, &agent_id, "task-f2-3");
    let pipe = pipe.with_current_voice_probe(Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        None
    }));

    pipe.on_closed().await;
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Standard);
    pipe.on_closed().await;
    assert_eq!(
        probes.load(Ordering::SeqCst),
        1,
        "第二次 on_closed 必须在 closed 闸门直接返回（不得再问判据/再调 exit_reflex）"
    );
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Standard);
    manager.remove(&agent_id);
}

/// F2-4：end_call 与 on_closed 并存幂等，且都不改任务状态
#[sqlx::test]
async fn f2_4_end_call_and_on_closed_are_idempotent_and_leave_task_untouched(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::ws::WsServerHandler;
    use common::enums::{AgentRuntimeMode, TaskStatus};

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-f2-4").await;
    let manager = AgentRuntimeStateManager::global();
    manager.remove(&agent_id);

    let started = super::call::start_call(&ctx, &agent_id, "F2 幂等")
        .await
        .expect("拨号应成功");
    for _ in 0..2 {
        let ended = super::call::end_call(&ctx, &agent_id)
            .await
            .expect("end_call 重复调用不得报错");
        assert_eq!(ended.mode, "standard");
    }
    let (pipe, _rx) = f2_pipe(&ctx, &agent_id, &started.task_id);
    let pipe = pipe.with_current_voice_probe(Arc::new(|_| None));
    pipe.on_closed().await;
    pipe.on_closed().await;
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Standard);

    // 任务状态不因任何一次挂断而改变（挂断 ≠ 活干完）
    let task = crate::service::dal::task::dal()
        .find_by_id(ctx.clone(), &started.task_id)
        .await
        .expect("读任务失败")
        .expect("通话任务必须存在");
    assert_eq!(
        task.po.status,
        TaskStatus::Pending,
        "end_call / on_closed 都不得改任务状态"
    );

    // 并发：全新一通电话后，end_call 与 on_closed 同时打（两边都幂等，都不得报错）
    let second = super::call::start_call(&ctx, &agent_id, "F2 并发")
        .await
        .expect("第二通拨号应成功");
    let (pipe, _rx) = f2_pipe(&ctx, &agent_id, &second.task_id);
    let pipe = pipe.with_current_voice_probe(Arc::new(|_| None));
    let (ended, ()) = tokio::join!(super::call::end_call(&ctx, &agent_id), async {
        pipe.on_closed().await
    },);
    assert_eq!(ended.expect("并发 end_call 不得报错").mode, "standard");
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Standard);
    manager.remove(&agent_id);
}

/// F2-5：拨号撞 409 且绑定任务是一通已无在途 WS 的语音通话 ⇒ `stale_call=true` 可判别
#[sqlx::test]
async fn f2_5_switch_required_reports_stale_call(pool: SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-f2-5").await;

    // 第一通拨号成功（真通话任务，无 WS）
    let first = super::call::start_call(&ctx, &agent_id, "第一通")
        .await
        .expect("首次拨号应成功");

    // 第二通：撞冲突
    let error = super::call::start_call(&ctx, &agent_id, "第二通")
        .await
        .expect_err("已被占用必须 409");
    assert_eq!(error.code_enum(), ErrorCode::Conflict);
    assert_eq!(kind_of(&error), Some("switch_required"));
    let field = error.field.as_ref().expect("冲突必须带 field");
    assert_eq!(
        field.get("stale_call").and_then(|v| v.as_bool()),
        Some(true),
        "绑定的是语音通话且无在途 WS ⇒ stale_call=true（残留 reflex 可判别）"
    );
    assert!(
        field
            .get("inflight_voice_id")
            .and_then(|v| v.as_str())
            .is_none(),
        "无在途槽位时 inflight_voice_id 必须是 null"
    );
    assert_eq!(
        field.get("bound_is_call").and_then(|v| v.as_bool()),
        Some(true),
        "第一通是真通话任务（描述锚可识别）"
    );
    // 冲突现场零变更：绑定仍是第一通
    let binding = crate::service::domain::runtime::soma_business::ReflexHost::global()
        .context(&agent_id)
        .expect("冲突后绑定必须仍在");
    assert_eq!(binding.task_id, first.task_id);

    reset_global_state(&agent_id, true).await;
}

/// F2-6：普通专注会话（绑定任务不是语音通话）撞 409 ⇒ stale_call=false（不误判）
#[sqlx::test]
async fn f2_6_non_call_reflex_conflict_keeps_409_and_not_stale(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::service::domain::runtime::soma_business::ReflexHost;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-f2-6").await;
    let manager = AgentRuntimeStateManager::global();
    manager.remove(&agent_id);
    assert!(manager.enter_reflex(&agent_id, Some("task-plain"), Some("proj-f2-6")));
    assert!(ReflexHost::global().ensure_started_with(
        &agent_id,
        Some(ReflexContext::new("proj-f2-6", "task-plain", "admin")),
    ));

    let error = super::call::start_call(&ctx, &agent_id, "打扰专注")
        .await
        .expect_err("必须 409");
    assert_eq!(error.code_enum(), ErrorCode::Conflict);
    let field = error.field.as_ref().expect("冲突必须带 field");
    assert_eq!(
        field.get("stale_call").and_then(|v| v.as_bool()),
        Some(false),
        "非通话任务的专注会话不得被判为死通话"
    );
    assert_eq!(
        field.get("bound_is_call").and_then(|v| v.as_bool()),
        Some(false)
    );
    reset_global_state(&agent_id, true).await;
}

/// F2-7：WS 建会话失败（耳装配失败，on_closed 永不到场）→ 绑定到本次通话的 reflex 被清
#[sqlx::test]
async fn f2_7_ws_open_failure_exits_bound_reflex(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::reflex::ReflexContext;
    use crate::service::domain::runtime::soma_business::ReflexHost;
    use common::enums::AgentRuntimeMode;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-f2-7").await;
    let manager = AgentRuntimeStateManager::global();
    manager.remove(&agent_id);
    let host = ReflexHost::global();
    assert!(manager.enter_reflex(&agent_id, Some("task-f2-7"), Some("proj-f2-7")));
    assert!(host.ensure_started_with(
        &agent_id,
        Some(ReflexContext::new("proj-f2-7", "task-f2-7", "admin")),
    ));

    // 绑定是别的任务：不清
    super::call_session::exit_reflex_if_bound_to(&ctx, &agent_id, "task-other").await;
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Reflex);

    // 绑定就是本次通话：清
    super::call_session::exit_reflex_if_bound_to(&ctx, &agent_id, "task-f2-7").await;
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Standard);
    assert!(host.context(&agent_id).is_none());
    manager.remove(&agent_id);
}

/// F2 判据纯函数：`stale_call_reflex` 真值表
#[test]
fn f2_stale_call_reflex_truth_table() {
    use super::call::stale_call_reflex;
    // 通话任务 + 无在途 ⇒ 死通话
    assert!(stale_call_reflex(true, Some("t1"), None));
    // 通话任务 + 在途是别的 voice_id ⇒ 绑定的是旧通话，死
    assert!(stale_call_reflex(true, Some("t1"), Some("t2")));
    // 通话任务 + 在途正好是它 ⇒ 真在通话
    assert!(!stale_call_reflex(true, Some("t1"), Some("t1")));
    // 非通话任务 ⇒ 恒 false
    assert!(!stale_call_reflex(false, Some("t1"), None));
    assert!(!stale_call_reflex(false, None, None));
}

/// F2-8（B13 不变量）：WS 断开 → (a) `runtime.mode` 不再是 reflex；(b) 再拨号不再 409
///
/// 端到端串起用户实际遇到的 409 死局：拨号 1 → 连接断开（`on_closed`）→
/// 立刻再拨号 2 必须成功（`SwitchRequired` 不再出现）。
#[sqlx::test]
async fn f2_8_after_ws_close_redial_is_not_409(pool: SqlitePool) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::pkg::ws::WsServerHandler;
    use common::enums::AgentRuntimeMode;

    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    init_global_storage().await;
    let agent_id = seed_agent(&ctx, "call-agent-f2-8").await;
    let manager = AgentRuntimeStateManager::global();
    manager.remove(&agent_id);

    // ① 拨号成功 → reflex 已进入
    let first = super::call::start_call(&ctx, &agent_id, "第一通")
        .await
        .expect("首次拨号应成功");
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Reflex);

    // ② 模拟该通话的 WS 断开（等价于浏览器掐断 / 页面刷新 / 收到 close frame）
    let (pipe, _rx) = f2_pipe(&ctx, &agent_id, &first.task_id);
    let pipe = pipe.with_current_voice_probe(Arc::new(|_| None));
    pipe.on_closed().await;

    // (a) 断开后 runtime.mode 不得再是 reflex
    assert_eq!(
        manager.get_mode(&agent_id),
        AgentRuntimeMode::Standard,
        "WS 断开后 runtime.mode 必须回落 standard（否则徽标仍专注模式）"
    );

    // (b) 立刻再拨号：不再 409
    let second = super::call::start_call(&ctx, &agent_id, "第二通")
        .await
        .expect("WS 断开后再拨号不得 409（这是本次修复的核心不变量）");
    assert_ne!(second.task_id, first.task_id, "新通话应建新任务");
    assert_eq!(manager.get_mode(&agent_id), AgentRuntimeMode::Reflex);

    // 收尾清理
    super::call::end_call(&ctx, &agent_id)
        .await
        .expect("收尾挂断不得报错");
    manager.remove(&agent_id);
}
