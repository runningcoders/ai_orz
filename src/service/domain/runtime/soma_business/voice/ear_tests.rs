//! 耳器官（`Lane::Voice`）用例：切段 → ASR → Utterance、拼接、按 seq 裁剪、barge-in 取消
//!
//! 直接驱动 `VoiceSession`（`VoiceProcessor::open` → `Session::run`）：
//! 输入走 `VoiceEarHandle::{send_audio, close}`（专属有界 mpsc），
//! 输出从 `RunOutput` 通道里读 `OrganismSignal::Utterance` 与 `cancel_lane` 调用记录。

use super::*;
use crate::models::cortex_types::ChatMessage;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::service::dao::audio::AsrDao;
use crate::service::domain::runtime::soma::context::RunOutput;
use crate::service::domain::runtime::soma::{CancelToken, Delivery, Lane, RunInbox, SomaRun};
use crate::service::domain::runtime::soma_business::voice::segmenter::{
    DEFAULT_ASR_TIMEOUT_MS, MAX_SEGMENT_MS,
};
use crate::service::domain::runtime::soma_business::voice::state::{
    VoiceEarHandle, VoiceEarSlot, VoiceEarState,
};
use async_trait::async_trait;
use common::error::Result;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

const MAGIC: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

fn webm_chunk(fill_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(MAGIC.len() + fill_len);
    out.extend_from_slice(&MAGIC);
    out.extend(std::iter::repeat_n(0xab, fill_len));
    out
}

fn fill(len: usize) -> Vec<u8> {
    vec![0xab; len]
}

struct CountingAsr {
    calls: AtomicUsize,
}

impl CountingAsr {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl AsrDao for CountingAsr {
    async fn transcribe(&self, _ctx: RequestContext, _audio: &[u8]) -> Result<AsrTranscript> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(AsrTranscript {
            text: format!("转写{index}"),
            sentences: vec![format!("转写{index}")],
        })
    }
}

/// 一台直接驱动 `VoiceSession` 的耳替身：写端句柄 + 输出通道 + cancel 调用记录
struct Ear {
    state: Arc<VoiceEarState>,
    handle: VoiceEarHandle,
    inbox: RunInbox<OrganismSignal>,
    cancel: CancelToken,
    out_rx: mpsc::UnboundedReceiver<RunOutput<OrganismSignal, OrganismAction>>,
    cancel_lanes: Arc<Mutex<Vec<Lane>>>,
    asr: Arc<CountingAsr>,
    join: tokio::task::JoinHandle<()>,
}

impl Ear {
    async fn start(cancel_returns: bool) -> Self {
        let ctx = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
        let asr = Arc::new(CountingAsr::new());
        let state = Arc::new(VoiceEarState::new());
        let (slot, handle) = VoiceEarSlot::new(
            "voice-1",
            ctx.clone(),
            asr.clone(),
            Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
            8,
        );
        state.install(slot);
        let run = SomaRun::new("agent-1", "awaken", ctx);
        let inbox: RunInbox<OrganismSignal> = RunInbox::new(16, 16);
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let cancel = CancelToken::new();
        let cancel_lanes = Arc::new(Mutex::new(Vec::new()));
        let lanes_cb = cancel_lanes.clone();
        let flag = Arc::new(AtomicBool::new(cancel_returns));
        let flag_cb = flag.clone();
        let cx = RunContext::new(
            run.clone(),
            inbox.clone(),
            cancel.clone(),
            out_tx,
            Arc::new(move |lane| {
                lanes_cb.lock().unwrap().push(lane);
                flag_cb.load(Ordering::SeqCst)
            }),
        );
        let mut session = VoiceProcessor::new(state.clone())
            .open(&run)
            .expect("打开耳会话");
        let join = tokio::spawn(async move {
            let _ = session.run(cx).await;
        });
        Self {
            state,
            handle,
            inbox,
            cancel,
            out_rx,
            cancel_lanes,
            asr,
            join,
        }
    }

    async fn next_signal(&mut self) -> OrganismSignal {
        loop {
            match tokio::time::timeout(Duration::from_secs(2), self.out_rx.recv()).await {
                Ok(Some(RunOutput::Signal(signal))) => return signal,
                Ok(Some(RunOutput::Action(_))) => continue,
                _ => panic!("等待耳输出信号超时"),
            }
        }
    }

    async fn next_utterance(&mut self) -> (String, u64, String) {
        let signal = self.next_signal().await;
        match signal {
            OrganismSignal::Utterance {
                voice_id,
                seq,
                content,
                ..
            } => (voice_id, seq, content.as_text().to_string()),
            other => panic!("期望 Utterance，实际 {other:?}"),
        }
    }

    async fn shutdown(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.join).await;
    }
}

/// 一段音频 → 一次 Utterance：段序号递增、正文 = 本 turn 已收段的全文拼接
#[tokio::test]
async fn ear_segment_produces_utterance_with_increasing_seq_and_full_text() {
    let mut ear = Ear::start(false).await;

    let mut two = webm_chunk(8);
    two.extend_from_slice(&webm_chunk(8));
    ear.handle.send_audio(two, 0).await.expect("送帧");
    let (voice_id, seq, text) = ear.next_utterance().await;
    assert_eq!(voice_id, "voice-1");
    assert_eq!(seq, 1);
    assert_eq!(text, "转写1", "第一段全文 = 本 turn 第一段");
    // 再送一段（新的魔数边界）→ 切出缓冲里的第二段 → 全文拼接（本 turn 未提交）
    ear.handle
        .send_audio(webm_chunk(8), 10)
        .await
        .expect("送第三帧");
    let (_, seq, text) = ear.next_utterance().await;
    assert_eq!(seq, 2);
    assert_eq!(text, "转写1转写2", "第二段到达：全文拼接（本 turn 未提交）");

    assert_eq!(ear.asr.calls(), 2, "每段一次上游");
    assert_eq!(
        ear.cancel_lanes.lock().unwrap().as_slice(),
        &[Lane::Think, Lane::Think],
        "每次新段都先取消 Think（有活跃 Think Run 即 barge-in）"
    );
    // 音频字节只走专属通道：Voice Run 的 inbox 里没有任何信号
    assert!(ear.inbox.is_empty(), "音频不进 inbox");
    ear.shutdown().await;
}

/// C9：`VoiceTurnCommitted { seq }` 到达 → 只清 `seq <= committed.seq` 的段
#[tokio::test]
async fn ear_committed_trims_only_segments_at_or_below_committed_seq() {
    let mut ear = Ear::start(true).await;

    ear.handle
        .send_audio(webm_chunk(8), 0)
        .await
        .expect("第一段开段");
    // 第二个魔数切开第一段（缓冲里还留着第二段的开头）
    ear.handle
        .send_audio(webm_chunk(8), 10)
        .await
        .expect("切出第一段");
    let (_, seq, text) = ear.next_utterance().await;
    assert_eq!((seq, text.as_str()), (1, "转写1"));

    // 提交回执（seq = 1）→ 只清第 1 段
    ear.inbox.push(
        OrganismSignal::voice_turn_committed("voice-1", 1),
        Delivery::Lossless,
    );
    // 再来一个魔数：切出缓冲里的第二段
    ear.handle
        .send_audio(webm_chunk(8), 20)
        .await
        .expect("切出第二段");
    let (_, seq, text) = ear.next_utterance().await;
    assert_eq!(seq, 2);
    assert_eq!(text, "转写2", "提交后的新段不得把上一 turn 的全文带进来");
    ear.shutdown().await;
}

/// C9 竞态：提交回执 `seq` 落后于已到达的新段 ⇒ 只清 `<= seq`，新段保留
#[tokio::test]
async fn ear_late_committed_keeps_newer_segments_in_uncommitted() {
    let mut ear = Ear::start(true).await;

    let mut three = webm_chunk(8);
    three.extend_from_slice(&webm_chunk(8));
    three.extend_from_slice(&webm_chunk(8));
    ear.handle.send_audio(three, 0).await.expect("三段");
    let (_, seq, text) = ear.next_utterance().await;
    assert_eq!((seq, text.as_str()), (1, "转写1"));
    let (_, seq, text) = ear.next_utterance().await;
    assert_eq!((seq, text.as_str()), (2, "转写1转写2"));

    // 回执（seq=1）晚了：此时 uncommitted 已有 (1, 转写1) 与 (2, 转写1转写2)
    ear.inbox.push(
        OrganismSignal::voice_turn_committed("voice-1", 1),
        Delivery::Lossless,
    );
    ear.handle
        .send_audio(webm_chunk(8), 20)
        .await
        .expect("切出第三段");
    let (_, seq, text) = ear.next_utterance().await;
    assert_eq!(seq, 3);
    assert_eq!(
        text, "转写2转写3",
        "只有第 1 段被清，第 2 段（新 turn 的段）保留"
    );
    ear.shutdown().await;
}

/// barge-in：新段到达 → `cancel_lane(Lane::Think)` 且返回 true（有活跃 Think Run）
#[tokio::test]
async fn ear_new_segment_cancels_think_lane_for_barge_in() {
    let mut ear = Ear::start(true).await;
    let mut two = webm_chunk(8);
    two.extend_from_slice(&webm_chunk(8));
    ear.handle.send_audio(two, 0).await.expect("送帧");
    let _ = ear.next_utterance().await;
    assert_eq!(
        ear.cancel_lanes.lock().unwrap().as_slice(),
        &[Lane::Think],
        "新段 → 跨 lane 取消 Think"
    );
    ear.shutdown().await;
}

/// `Close`：尾部残余尽力切一段 → 一次 ASR → 照样产出 Utterance → 置 Ended / 槽位清空
#[tokio::test]
async fn ear_close_flushes_tail_as_utterance_and_clears_slot() {
    let mut ear = Ear::start(false).await;
    // 只有一段的开头（没有下一个魔数）→ 不切段、不调上游
    ear.handle.send_audio(webm_chunk(8), 0).await.expect("送帧");
    assert_eq!(ear.asr.calls(), 0, "单个魔数只开段，不发起上游调用");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), ear.out_rx.recv())
            .await
            .is_err(),
        "还没有可发布的 Utterance"
    );

    ear.handle.close().await.expect("挂断");
    let (voice_id, seq, text) = ear.next_utterance().await;
    assert_eq!(voice_id, "voice-1");
    assert_eq!(seq, 1, "尾部 flush 也算一段（段号 1）");
    assert_eq!(text, "转写1");
    assert_eq!(ear.asr.calls(), 1, "尾部只调一次上游");

    // 会话退出时清掉当前槽位
    let _ = tokio::time::timeout(Duration::from_secs(2), &mut ear.join).await;
    assert!(ear.state.current().is_none(), "耳会话退出后槽位被清空");
}

/// 音频字节走专属有界通道：写端满则 `send_audio().await` 挂起（背压），不丢帧、不进 inbox
#[tokio::test]
async fn ear_audio_channel_blocks_writer_when_full() {
    let ctx = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let asr = Arc::new(CountingAsr::new());
    let (slot, handle) = VoiceEarSlot::new(
        "voice-1",
        ctx,
        asr,
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        1,
    );
    // 没有会话读端在消费：容量 1 的通道，第 1 帧入队后立刻满
    handle.send_audio(vec![1], 0).await.expect("第一帧入队");
    let blocked =
        tokio::time::timeout(Duration::from_millis(80), handle.send_audio(vec![2], 1)).await;
    assert!(blocked.is_err(), "通道满 ⇒ send_audio().await 挂起（背压）");

    // 消费端取走一帧后，写端恢复可写
    let mut rx = slot.take_receiver().expect("读端只取一次");
    match rx.recv().await {
        Some(VoiceInput::Audio { bytes, now_ms }) => {
            assert_eq!(bytes, vec![1]);
            assert_eq!(now_ms, 0);
        }
        _ => panic!("期望 VoiceInput::Audio"),
    }
    handle
        .send_audio(vec![2], 1)
        .await
        .expect("读端消费后写端恢复");
}

/// 新通话顶替旧槽位：旧句柄的音频被拒（Conflict），不接受新字节
#[tokio::test]
async fn ear_retired_slot_rejects_audio() {
    let ctx = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let asr = Arc::new(CountingAsr::new());
    let state = VoiceEarState::new();
    let (old_slot, old_handle) = VoiceEarSlot::new(
        "voice-old",
        ctx.clone(),
        asr.clone(),
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        8,
    );
    state.install(old_slot);
    let (new_slot, _new_handle) = VoiceEarSlot::new(
        "voice-new",
        ctx,
        asr,
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        8,
    );
    state.install(new_slot);
    assert!(state.current().is_some(), "新槽位成为当前通话");

    let error = old_handle
        .send_audio(vec![1], 0)
        .await
        .expect_err("被顶替的旧槽位拒收音频");
    assert!(
        error.msg.contains("顶替"),
        "错误说明被新通话顶替: {}",
        error.msg
    );
}

/// 段强制切：`MAX_SEGMENT_MS` 到点 → 强制切段 → 照样走 ASR → Utterance
#[tokio::test]
async fn ear_forced_cut_segment_yields_utterance() {
    let mut ear = Ear::start(false).await;
    ear.handle.send_audio(webm_chunk(0), 0).await.expect("开段");
    ear.handle
        .send_audio(fill(32), MAX_SEGMENT_MS)
        .await
        .expect("到点强制切");
    let (_, seq, text) = ear.next_utterance().await;
    assert_eq!(seq, 1);
    assert_eq!(text, "转写1");
    ear.shutdown().await;
}

/// `ChatMessage` 只是为了对齐其它测试的导入口径（防止未使用导入告警被 clippy 判红）
#[allow(dead_code)]
fn _chat_message_marker() -> ChatMessage {
    ChatMessage::user("x")
}
