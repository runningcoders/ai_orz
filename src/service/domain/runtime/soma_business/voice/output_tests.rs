//! 下行「口」器官用例：句读切句 / 超长兜底 / 冲尾句 / 非语音不误触发 / 逐块不聚合 / barge-in

use super::*;
use crate::models::cortex_types::{ThinkResult, TokenUsage};
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::service::dao::audio::{AsrDao, AudioChunkStream};
use crate::service::domain::runtime::soma::{CancelToken, Lane, Soma, SomaSystem, SubmitOutcome};
use crate::service::domain::runtime::soma_business::signal::UtteranceContent;
use crate::service::domain::runtime::soma_business::test_support::{
    ScriptBrain, Step, TestContext, message, test_ctx, wait_until,
};
use crate::service::domain::runtime::soma_business::voice::state::VoiceEarSlot;
use crate::service::domain::runtime::soma_business::{
    OrganismAssembler, OrganismRouter, OrganismSignal, ThinkBrain, ThinkDelta, ThinkError,
    ThinkOutputEffector, ThinkProcessor, ThinkRequest, ThinkStreamEvent,
};
use async_trait::async_trait;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::mpsc;

// ────────────────────────── 替身 ──────────────────────────

#[derive(Default)]
struct RecordingSink {
    frames: Mutex<Vec<String>>,
}

impl RecordingSink {
    fn frames(&self) -> Vec<String> {
        self.frames.lock().unwrap().clone()
    }
}

#[async_trait]
impl CallFrameSink for RecordingSink {
    async fn send_text(&self, text: String) -> Result<()> {
        self.frames.lock().unwrap().push(text);
        Ok(())
    }
}

struct NoopAsr;

#[async_trait]
impl AsrDao for NoopAsr {
    async fn transcribe(&self, _ctx: RequestContext, _audio: &[u8]) -> Result<AsrTranscript> {
        Ok(AsrTranscript {
            text: "转写".into(),
            sentences: vec!["转写".into()],
        })
    }
}

fn chunk(bytes: &[u8], seq: u32, last: bool) -> AudioChunk {
    AudioChunk {
        bytes: bytes.to_vec(),
        seq,
        last,
    }
}

/// 两个块就走完的嘴巴（内容块 + 终结帧）
#[derive(Default)]
struct FixedTts {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl TtsDao for FixedTts {
    async fn synthesize(&self, _ctx: RequestContext, _text: &str) -> Result<Vec<AudioChunk>> {
        Ok(Vec::new())
    }

    async fn synthesize_stream(
        &self,
        _ctx: RequestContext,
        text: &str,
    ) -> Result<AudioChunkStream> {
        self.calls.lock().unwrap().push(text.to_string());
        let chunks = vec![Ok(chunk(&[1, 2, 3], 0, false)), Ok(chunk(&[], 1, true))];
        Ok(Box::pin(futures_util::stream::iter(chunks)))
    }
}

/// 逐块门控的嘴巴：测试控制块何时到达（证明「首块到达即发帧」，不是攒完再发）
#[derive(Default)]
struct GatedTts {
    calls: Mutex<Vec<String>>,
    tx: Mutex<Option<mpsc::UnboundedSender<Result<AudioChunk>>>>,
}

impl GatedTts {
    fn send(&self, item: Result<AudioChunk>) {
        let guard = self.tx.lock().unwrap();
        guard.as_ref().expect("流尚未打开").send(item).unwrap();
    }
}

#[async_trait]
impl TtsDao for GatedTts {
    async fn synthesize(&self, _ctx: RequestContext, _text: &str) -> Result<Vec<AudioChunk>> {
        Ok(Vec::new())
    }

    async fn synthesize_stream(
        &self,
        _ctx: RequestContext,
        text: &str,
    ) -> Result<AudioChunkStream> {
        self.calls.lock().unwrap().push(text.to_string());
        let (tx, rx) = mpsc::unbounded_channel::<Result<AudioChunk>>();
        *self.tx.lock().unwrap() = Some(tx);
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }
}

struct FixedMouth {
    tts: Arc<dyn TtsDao>,
    calls: Mutex<Vec<String>>,
}

impl FixedMouth {
    fn new(tts: Arc<dyn TtsDao>) -> Self {
        Self {
            tts,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl VoiceMouthProvider for FixedMouth {
    async fn mouth(&self, _ctx: RequestContext, agent_id: &str) -> Result<Arc<dyn TtsDao>> {
        self.calls.lock().unwrap().push(agent_id.to_string());
        Ok(self.tts.clone())
    }
}

fn run_with(ctx: &RequestContext, voice_id: Option<&str>) -> SomaRun {
    SomaRun::new("agent-1", "awaken", ctx.clone()).with_voice_id(voice_id.map(str::to_string))
}

fn voice_run(ctx: &RequestContext) -> SomaRun {
    run_with(ctx, Some("call-1"))
}

fn audio_of(frame: &str) -> Vec<u8> {
    let value: serde_json::Value = serde_json::from_str(frame).expect("帧应为 JSON");
    let b64 = value
        .get("audio")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .unwrap_or_default()
}

fn delta(content: &str) -> OrganismAction {
    OrganismAction::ThinkDelta {
        content: content.to_string(),
        reasoning: "推理不念".to_string(),
    }
}

fn ear_with_sink(
    voice_id: &str,
    ctx: &RequestContext,
) -> (Arc<VoiceEarState>, Arc<VoiceEarSlot>, Arc<RecordingSink>) {
    let state = Arc::new(VoiceEarState::new());
    let (slot, _handle) = VoiceEarSlot::new(
        voice_id,
        ctx.clone(),
        Arc::new(NoopAsr),
        Duration::from_millis(50),
        8,
    );
    let sink = Arc::new(RecordingSink::default());
    slot.set_sink(sink.clone());
    state.install(slot.clone());
    (state, slot, sink)
}

// ────────────────────────── 句读切句器 ──────────────────────────

#[test]
fn cutter_splits_on_terminators_into_multiple_sentences() {
    let mut cutter = SentenceCutter::new(VoiceSpeechConfig::default());
    let got = cutter.push("你好。今天天气怎么样？我很好！");
    assert_eq!(got, vec!["你好。", "今天天气怎么样？", "我很好！"]);
    assert_eq!(cutter.buffered(), "");
    assert_eq!(cutter.flush(), None, "空缓冲 flush 不产句");
}

#[test]
fn cutter_holds_text_without_terminator_until_flush() {
    let mut cutter = SentenceCutter::new(VoiceSpeechConfig::default());
    assert!(cutter.push("没有标点的半句").is_empty());
    assert_eq!(cutter.flush().as_deref(), Some("没有标点的半句"));
    assert_eq!(cutter.flush(), None, "flush 后缓冲已清空");
}

#[test]
fn cutter_forced_cut_without_punctuation_at_max_chars() {
    let mut cutter = SentenceCutter::new(VoiceSpeechConfig::from_terminators_and_max("。", 4));
    let got = cutter.push("一二三四五六七八");
    assert_eq!(
        got,
        vec!["一二三四", "五六七八"],
        "无标点超长句按 max_chars 强切（两段各 4 字）"
    );
    assert_eq!(cutter.buffered(), "");
}

#[test]
fn cutter_prefers_soft_break_within_max_chars() {
    let mut cutter = SentenceCutter::new(VoiceSpeechConfig::from_terminators_and_max("。", 6));
    let got = cutter.push("你好呀，今天");
    assert_eq!(got, vec!["你好呀，"], "强切优先在软停顿（逗号）之后断");
    assert_eq!(cutter.buffered(), "今天");
    assert_eq!(cutter.flush().as_deref(), Some("今天"));
}

#[test]
fn cutter_terminators_are_configurable() {
    let narrow = VoiceSpeechConfig::from_terminators_and_max("。", 100);
    let mut cutter = SentenceCutter::new(narrow);
    assert_eq!(
        cutter.push("好！好。"),
        vec!["好！好。"],
        "只配了 。时 ！ 不算句末（阈值可配）"
    );
    let mut wide = SentenceCutter::new(VoiceSpeechConfig::default());
    assert_eq!(wide.push("好！好。"), vec!["好！", "好。"], "默认含 ！");
}

#[test]
fn default_config_embeds_voice_section() {
    let config: common::config::AppConfig =
        toml::from_str(crate::config::DEFAULT_CONFIG_EMBEDDED).expect("默认配置应可解析");
    assert_eq!(config.voice.speech_max_chars, 120);
    assert!(config.voice.sentence_terminators.contains('。'));
    let speech = VoiceSpeechConfig::from_config(&config.voice);
    assert!(speech.terminators.contains(&'？'));
    assert_eq!(speech.max_chars, 120);
}

// ────────────────────────── 效应器 ──────────────────────────

/// 非语音 Run：即使有活跃通话槽位（有 sink），也一个字都不念
#[tokio::test]
async fn non_voice_run_does_not_trigger_speech() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let tts = Arc::new(FixedTts::default());
    let mouth = Arc::new(FixedMouth::new(tts.clone()));
    let effector = VoiceOutputEffector::new(mouth.clone(), state);

    let text_run = run_with(&ctx, None);
    effector.execute(&text_run, delta("你好。")).await.unwrap();
    effector
        .execute(
            &text_run,
            OrganismAction::VoiceSpeechEnd {
                voice_id: "call-1".into(),
            },
        )
        .await
        .unwrap();

    assert!(mouth.calls().is_empty(), "非语音 Run 不得取嘴巴");
    assert!(
        tts.calls.lock().unwrap().is_empty(),
        "非语音 Run 不得调 TTS"
    );
    assert!(sink.frames().is_empty(), "非语音 Run 不得发语音帧");
}

/// 思考流结束（VoiceSpeechEnd）冲尾句：无句末标点的半句也要念
#[tokio::test]
async fn voice_speech_end_flushes_tail_sentence() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let tts = Arc::new(FixedTts::default());
    let mouth = Arc::new(FixedMouth::new(tts.clone()));
    let effector = VoiceOutputEffector::new(mouth.clone(), state);

    let run = voice_run(&ctx);
    effector
        .execute(&run, delta("没有标点的尾句"))
        .await
        .unwrap();
    assert!(
        tts.calls.lock().unwrap().is_empty(),
        "没有句末标点不提前切句（等收尾边界）"
    );
    effector
        .execute(
            &run,
            OrganismAction::VoiceSpeechEnd {
                voice_id: "call-1".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(tts.calls.lock().unwrap().as_slice(), ["没有标点的尾句"]);
    assert_eq!(sink.frames().len(), 2, "内容块 + 终结帧");
}

/// 逐块不聚合：流还没结束时，首块已经以帧形式到达 sink
#[tokio::test]
async fn tts_chunks_are_streamed_chunk_by_chunk_without_aggregation() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let tts = Arc::new(GatedTts::default());
    let mouth = Arc::new(FixedMouth::new(tts.clone()));
    let effector = Arc::new(VoiceOutputEffector::new(mouth.clone(), state));

    let run = voice_run(&ctx);
    let trigger = {
        let effector = effector.clone();
        let run = run.clone();
        tokio::spawn(async move { effector.execute(&run, delta("你好。")).await })
    };
    wait_until(|| tts.calls.lock().unwrap().len() == 1).await;
    // 流还没结束（终结帧未发）→ 首块必须已经到达 sink
    tts.send(Ok(chunk(&[9, 8], 0, false)));
    wait_until(|| sink.frames().len() == 1).await;
    let first = sink.frames()[0].clone();
    assert_eq!(audio_of(&first), vec![9, 8], "首块即帧（未聚合）");
    assert!(!trigger.is_finished(), "流仍挂着：此刻只发到第一块");
    // 终结帧到达 → 流结束 → 任务完成
    tts.send(Ok(chunk(&[], 1, true)));
    trigger.await.unwrap().unwrap();
    assert_eq!(sink.frames().len(), 2, "终结帧也发了（不私吞不补发）");
}

/// 帧契约：kind=speech + audio/seq/last 与既有 TtsFrame 同名字段
#[tokio::test]
async fn speech_frame_has_contract_fields() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let tts = Arc::new(FixedTts::default());
    let effector = VoiceOutputEffector::new(Arc::new(FixedMouth::new(tts)), state);
    effector
        .execute(&voice_run(&ctx), delta("你好。"))
        .await
        .unwrap();

    let frames = sink.frames();
    assert_eq!(frames.len(), 2);
    let v: serde_json::Value = serde_json::from_str(&frames[0]).unwrap();
    assert_eq!(v["kind"], "speech");
    assert_eq!(v["sentence"], 1);
    assert_eq!(v["seq"], 0);
    assert_eq!(v["last"], false);
    assert_eq!(audio_of(&frames[0]), vec![1, 2, 3]);
    let last: serde_json::Value = serde_json::from_str(&frames[1]).unwrap();
    assert_eq!(last["last"], true);
    assert_eq!(last["audio"], "", "终结帧音频为空串");
}

/// 阈值可配：max_chars 变小后，同一文本切得更碎
#[tokio::test]
async fn effector_threshold_is_configurable() {
    let ctx = test_ctx().await;
    let (state, _slot, _sink) = ear_with_sink("call-1", &ctx);
    let tts = Arc::new(FixedTts::default());
    let effector = VoiceOutputEffector::new(Arc::new(FixedMouth::new(tts.clone())), state)
        .with_config(VoiceSpeechConfig::from_terminators_and_max("。", 3));
    effector
        .execute(&voice_run(&ctx), delta("一二三四五。"))
        .await
        .unwrap();
    assert_eq!(
        tts.calls.lock().unwrap().as_slice(),
        ["一二三", "四五。"],
        "max_chars=3：先强切 3 字，再按句号收尾"
    );
}

/// barge-in：取消令牌翻位 → 停止播报、不再发帧；尾部不被冲出来
#[tokio::test]
async fn cancelled_run_stops_speaking_and_never_flushes() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let tts = Arc::new(GatedTts::default());
    let effector = Arc::new(VoiceOutputEffector::new(
        Arc::new(FixedMouth::new(tts.clone())),
        state,
    ));

    let run = voice_run(&ctx);
    let trigger = {
        let effector = effector.clone();
        let run = run.clone();
        tokio::spawn(async move { effector.execute(&run, delta("你好。")).await })
    };
    wait_until(|| tts.calls.lock().unwrap().len() == 1).await;
    tts.send(Ok(chunk(&[1], 0, false)));
    wait_until(|| sink.frames().len() == 1).await;
    // 耳侧 barge-in：翻本 Run 的取消令牌（与中枢槽位同一份）
    run.cancel_token().cancel();
    trigger.await.unwrap().unwrap();
    assert_eq!(sink.frames().len(), 1, "取消后不再发帧");

    // 被取消的 Run 即使再收到增量 + 收尾边界也不得发声
    effector.execute(&run, delta("尾巴")).await.unwrap();
    effector
        .execute(
            &run,
            OrganismAction::VoiceSpeechEnd {
                voice_id: "call-1".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(tts.calls.lock().unwrap().len(), 1, "取消后不再调 TTS");
}

// ────────────────────────── e2e（Utterance → Think → 口 → 帧） ──────────────────────────

/// 固定推一串 delta 再 Final 的大脑
struct DeltaBrain {
    deltas: Vec<String>,
}

#[async_trait]
impl ThinkBrain for DeltaBrain {
    async fn stream(
        &self,
        _run: &SomaRun,
        _request: ThinkRequest,
        on_event: &(dyn Fn(ThinkStreamEvent) + Send + Sync),
        _cancel: CancelToken,
    ) -> std::result::Result<ThinkResult, ThinkError> {
        for d in &self.deltas {
            on_event(ThinkStreamEvent::Delta(ThinkDelta {
                content: d.clone(),
                reasoning: String::new(),
            }));
        }
        Ok(ThinkResult::Final {
            content: self.deltas.concat(),
            usage: TokenUsage::default(),
            reasoning_items: Vec::new(),
        })
    }
}

fn system_with_output(
    ctx: &RequestContext,
    brain: Arc<dyn ThinkBrain>,
    ear: Arc<VoiceEarState>,
) -> SomaSystem<OrganismSignal, OrganismAction> {
    let soma = Soma::<OrganismSignal, OrganismAction>::builder()
        .router(Arc::new(OrganismRouter))
        .processor(
            Lane::Think,
            Arc::new(ThinkProcessor::new(
                Arc::new(TestContext::new()),
                brain,
                Default::default(),
            )),
        )
        .effector(Arc::new(VoiceOutputEffector::new(
            Arc::new(FixedMouth::new(Arc::new(FixedTts::default()))),
            ear,
        )))
        .build()
        .expect("soma 应构建成功");
    SomaSystem::start("agent-1", "awaken", ctx.clone(), Arc::new(soma)).expect("实例应启动成功")
}

/// 装配顺序锁：经 `OrganismAssembler` 真实接线（含声明支持 ThinkDelta 的
/// `ThinkOutputEffector`）后，语音 Run 的 delta 仍到达口器官（口在投影效应器之前注册）
#[tokio::test]
async fn assembler_wires_output_effector_before_think_output_effector() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("done".into())]));
    let organism = OrganismAssembler::new(Arc::new(TestContext::new()), brain)
        .voice_state(state)
        .voice_mouth(Arc::new(FixedMouth::new(Arc::new(FixedTts::default()))))
        .effector(Arc::new(ThinkOutputEffector::new()))
        .build()
        .expect("装配应成功");
    let sys = organism
        .start("agent-1", "awaken", ctx.clone())
        .expect("实例应启动成功");
    assert_eq!(
        sys.submit(OrganismSignal::utterance(
            "call-1",
            1,
            UtteranceContent::Text("你好".into()),
            Some(Arc::new(ctx.clone())),
        )),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| sink.frames().len() == 2).await;
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// e2e 语音：Utterance 唤醒 Think → ThinkDelta 流式成句 → VoiceSpeechEnd 冲尾句 → 帧到 sink
#[tokio::test]
async fn voice_utterance_runs_think_and_speaks_through_output_effector() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("done".into())]));
    let sys = system_with_output(&ctx, brain, state);
    assert_eq!(
        sys.submit(OrganismSignal::utterance(
            "call-1",
            1,
            UtteranceContent::Text("你好".into()),
            Some(Arc::new(ctx.clone())),
        )),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| sink.frames().len() == 2).await;
    let v: serde_json::Value = serde_json::from_str(&sink.frames()[0]).unwrap();
    assert_eq!(v["kind"], "speech");
    assert_eq!(v["sentence"], 1);
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// e2e 非语音：Message 唤醒 Think，delta 带句号也不得发声
#[tokio::test]
async fn message_run_with_terminator_delta_does_not_speak() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let brain = Arc::new(DeltaBrain {
        deltas: vec!["你好。".into()],
    });
    let sys = system_with_output(&ctx, brain, state);
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    assert!(sink.frames().is_empty(), "非语音场景不误触发下行口");
    sys.shutdown();
}

// ────────────────────────── F3：终态正文兜底（不发增量的通道也要出声） ──────────────────────────

/// 语音 Run + 只回终态不回增量的通道（Responses 旧行为 / non_stream / 降级聚合）：
/// 终态正文兜底补一条 ThinkDelta ⇒ 口器官切句、合成、发 speech 帧（B4 主用例）
#[tokio::test]
async fn voice_run_with_silent_final_brain_still_speaks() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    // FinalSilent：一次 on_delta 都不调，只回 Final 终态（复现 Responses 旧路径）
    let brain = Arc::new(ScriptBrain::new(vec![Step::FinalSilent(
        "这是终态正文。".into(),
    )]));
    let sys = system_with_output(&ctx, brain, state);
    assert_eq!(
        sys.submit(OrganismSignal::utterance(
            "call-1",
            1,
            UtteranceContent::Text("你好".into()),
            Some(Arc::new(ctx.clone())),
        )),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| sink.frames().len() == 2).await;
    let v: serde_json::Value = serde_json::from_str(&sink.frames()[0]).unwrap();
    assert_eq!(v["kind"], "speech", "终态正文兜底后口器官必须发 speech 帧");
    assert_eq!(v["sentence"], 1);
    assert_eq!(
        audio_of(&sink.frames()[0]),
        vec![1, 2, 3],
        "帧音频来自 TTS 合成（兜底 delta → 切句 → 合成）"
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// 反例（B4）：本轮已有正文增量 ⇒ 不重发终态正文（否则整段读两遍）
#[tokio::test]
async fn voiced_run_with_streamed_deltas_does_not_resend_final() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    // DeltaBrain：先推一条正文增量「你好。」再回终态（content 同为「你好。」）
    let brain = Arc::new(DeltaBrain {
        deltas: vec!["你好。".into()],
    });
    let sys = system_with_output(&ctx, brain, state);
    assert_eq!(
        sys.submit(OrganismSignal::utterance(
            "call-1",
            1,
            UtteranceContent::Text("你好".into()),
            Some(Arc::new(ctx.clone())),
        )),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| sink.frames().len() == 2).await;
    wait_until(|| !sys.is_active(Lane::Think)).await;
    assert_eq!(
        sink.frames().len(),
        2,
        "已有增量：整段只念一次（一句 = 1 内容帧 + 1 终结帧；重发会变 4 帧）"
    );
    sys.shutdown();
}

/// 非语音 Run（文本对话）+ 只回终态的通道：兜底不得触发口器官（B9 文本行为不变）
#[tokio::test]
async fn text_run_with_silent_final_brain_never_speaks() {
    let ctx = test_ctx().await;
    let (state, _slot, sink) = ear_with_sink("call-1", &ctx);
    let brain = Arc::new(ScriptBrain::new(vec![Step::FinalSilent(
        "文字回答。".into(),
    )]));
    let sys = system_with_output(&ctx, brain, state);
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    assert!(
        sink.frames().is_empty(),
        "非语音 Run 的终态正文兜底不得跑到口器官"
    );
    sys.shutdown();
}
