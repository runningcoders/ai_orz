//! 语音下行「口」器官：`ThinkDelta`（token 流）→ 句读 → 整句 → TTS 流 → WS 文本帧
//!
//! 方案 `voice-in-soma-plan-v1` §3.5：
//!
//! ```text
//! 大脑流式产出（ThinkDelta = 只有 content 是「要说的话」，reasoning 不念）
//!    │
//! 口（VoiceOutputEffector）：SentenceCutter 按句读成句（标点 / 长度阈值兜底）
//!    │  整句
//! TtsDao::synthesize_stream（既有流式通道，逐块吐，**不聚合**）
//!    │  每块 → 一帧 {"kind":"speech","sentence":n,"audio":"<b64>","seq":k,"last":bool}
//! 通话的 CallFrameSink（与耳共用同一条 WS 文本帧出口）
//! ```
//!
//! # 三条不变量
//!
//! 1. **只吃 `ThinkDelta`**：口发声的正文唯一来源是 token 流（`content`）；`reasoning`
//!    不念、`VoiceTurn.reply` 不重读（那是提交点的记录，不是播报源）。
//!    `VoiceSpeechEnd` 是不带正文的**收尾边界**，只触发「冲尾句」。
//! 2. **非语音 Run 不发声**：判据是 `SomaRun.voice_id`（Run 粒度，由信号带到 Run 上）。
//!    不能按「当前是否有通话」判——同 Agent 通话期间仍可能有并行的文字对话 Run。
//! 3. **逐块吐，不聚合**：`synthesize_stream` 的每一块到了就编码成帧发走（首块到达 =
//!    首帧发出）；不新增第二份 TTS 实现，也不自己攒完整段音频再发。
//!
//! # 为什么需要 `VoiceSpeechEnd`
//!
//! 中枢的动作派发是「按注册顺序匹配到**第一个** supports 的效应器」
//! （`soma/system.rs::enqueue_action`）：`ThinkRound` 归 `ThinkOutputEffector`（AOP 投影）、
//! `VoiceTurn` 归 `VoiceTurnEffector`（提交点）。口器官要在「思考流结束」时把无句末标点的
//! 尾句冲出来，又不能抢走那两条动作，所以由 `ThinkSession` 在语音出口多发一条独立的
//! [`OrganismAction::VoiceSpeechEnd`]（不带正文）。
//!
//! # barge-in
//!
//! `SomaRun` 携带 Run 级取消令牌（与中枢槽位同一份）：耳侧 `cancel_lane(Lane::Think)`
//! 翻位 → 口的流式循环立刻 `select!` 退出，不冲尾句、不发剩余块。被取消的 Run 走不到
//! `VoiceSpeechEnd`，状态机也按 `run_id` 隔离（新 Run 的 delta 到来即重建句读缓冲）。

use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AudioChunk;
use crate::service::dao::audio::TtsDao;
use crate::service::domain::runtime::soma::{Effector, SomaRun};
use crate::service::domain::runtime::soma_business::OrganismAction;
use crate::service::domain::runtime::soma_business::voice::ear::CallFrameSink;
use crate::service::domain::runtime::soma_business::voice::state::VoiceEarState;
use async_trait::async_trait;
use base64::Engine;
use common::error::Result;
use futures_util::StreamExt;
use std::sync::{Arc, Mutex};

/// 一句的长度阈值下限（`max_chars = 0` 的配置按 1 兜底，避免死循环）
const MIN_SPEECH_MAX_CHARS: usize = 1;

/// 无标点超长句的「软停顿」字符：强切时优先在它们之后断（少切在词中间）
const SOFT_BREAK_CHARS: &str = "，,、：:; \t";

/// 口器官的句读阈值（**预算不是魔法数**：来自 `[voice]` 配置段）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceSpeechConfig {
    /// 句末标点集合（命中即切句，标点保留在句尾）
    pub terminators: Vec<char>,
    /// 一句的长度阈值（字符数）：无句末标点时按此兜底强切
    pub max_chars: usize,
}

impl Default for VoiceSpeechConfig {
    fn default() -> Self {
        Self::from_terminators_and_max("。！？；.!?;\n", 120)
    }
}

impl VoiceSpeechConfig {
    /// 由标点集合字符串 + 长度阈值构造（归一化：去重、去空白，阈值至少 1）
    pub fn from_terminators_and_max(terminators: &str, max_chars: usize) -> Self {
        let mut chars: Vec<char> = Vec::new();
        for ch in terminators.chars() {
            if !chars.contains(&ch) {
                chars.push(ch);
            }
        }
        Self {
            terminators: chars,
            max_chars: max_chars.max(MIN_SPEECH_MAX_CHARS),
        }
    }

    /// 从系统配置段（`common::config::VoiceConfig`，即 `[voice]`）映过来
    pub fn from_config(config: &common::config::VoiceConfig) -> Self {
        Self::from_terminators_and_max(&config.sentence_terminators, config.speech_max_chars)
    }

    /// 现场读系统配置（`src/config.rs::try_get()` 未初始化时回落 [`Default`]）
    pub fn resolve() -> Self {
        match crate::config::try_get() {
            Some(config) => Self::from_config(&config.voice),
            None => Self::default(),
        }
    }
}

/// 句读切句器（纯同步、零 IO、零时钟）
///
/// 两条切句判据：
/// 1. **句末标点**（主判据）：`terminators` 里任一字符出现即切，标点留在句尾；
/// 2. **长度阈值**（兜底）：无标点时缓冲 char 数达到 `max_chars` 强制切 ——
///    优先在最后一个软停顿（`，,、：:` 空白）之后断，没有软停顿才硬切在 `max_chars`。
///
/// `flush()` 用于思考流结束（`VoiceSpeechEnd`）：把没有句末标点的尾句冲出来。
pub struct SentenceCutter {
    config: VoiceSpeechConfig,
    buf: String,
}

impl SentenceCutter {
    /// 按阈值新建切句器
    pub fn new(config: VoiceSpeechConfig) -> Self {
        Self {
            config,
            buf: String::new(),
        }
    }

    /// 当前阈值（诊断 / 测试）
    pub fn config(&self) -> &VoiceSpeechConfig {
        &self.config
    }

    /// 还没成句的缓冲（诊断 / 测试）
    pub fn buffered(&self) -> &str {
        &self.buf
    }

    /// 喂一段 token 增量，吐出本次新成句的整句（可 0..N 句；已 trim，空句不吐）
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        if delta.is_empty() {
            return Vec::new();
        }
        self.buf.push_str(delta);
        self.drain_ready()
    }

    /// 思考流结束：把缓冲里剩余的尾句冲出来（trim 后为空 ⇒ `None`）
    pub fn flush(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.buf);
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    /// 反复抽取「已可成句」的前缀
    fn drain_ready(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(end) = self.next_cut() {
            let rest = self.buf.split_off(end);
            let sentence = std::mem::replace(&mut self.buf, rest);
            let trimmed = sentence.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        out
    }

    /// 找下一个切点（字节下标，切在它之前）：长度窗口内标点优先，超窗则强切
    ///
    /// 判据顺序固定为「先看前 `max_chars` 个字符」：
    /// - 窗口内命中句末标点 → 切在标点后（主判据）；
    /// - 窗口用完还没标点 → 走长度阈值强切（兜底，不让首句无限拖住 TTS）。
    fn next_cut(&self) -> Option<usize> {
        let mut count = 0usize;
        for (index, ch) in self.buf.char_indices() {
            count += 1;
            if self.config.terminators.contains(&ch) {
                return Some(index + ch.len_utf8());
            }
            if count >= self.config.max_chars {
                return Some(self.strong_cut_index());
            }
        }
        None
    }

    /// 强切点：在 `max_chars` 个字符内找最后一个软停顿（在其后断），没有则硬切
    fn strong_cut_index(&self) -> usize {
        let mut last_soft_end: Option<usize> = None;
        let mut hard_end = self.buf.len();
        for (count, (index, ch)) in self.buf.char_indices().enumerate() {
            if count >= self.config.max_chars {
                hard_end = index;
                break;
            }
            if SOFT_BREAK_CHARS.contains(ch) {
                let end = index + ch.len_utf8();
                // 软停顿落在阈值以内才可用；在阈值边界上等同硬切
                if count + 1 < self.config.max_chars {
                    last_soft_end = Some(end);
                }
            }
        }
        last_soft_end.unwrap_or(hard_end)
    }
}

/// 嘴巴取用端口：一句话 → 一个 TTS DAO（测试可注入替身）
///
/// 生产实现 [`RuntimeVoiceMouth`] 每次现场经 `senses::mouth_for` 解析（配置变更
/// 下一句即生效），不做任何缓存。
#[async_trait]
pub trait VoiceMouthProvider: Send + Sync + 'static {
    /// 解析本 Agent 的嘴巴（TTS）DAO
    async fn mouth(&self, ctx: RequestContext, agent_id: &str) -> Result<Arc<dyn TtsDao>>;
}

/// 生产嘴巴取用：`senses::mouth_for`（get_agent → wake_senses → mouth_dao）
pub struct RuntimeVoiceMouth;

impl RuntimeVoiceMouth {
    /// 新建
    pub fn new() -> Self {
        Self
    }
}

impl Default for RuntimeVoiceMouth {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl VoiceMouthProvider for RuntimeVoiceMouth {
    async fn mouth(&self, ctx: RequestContext, agent_id: &str) -> Result<Arc<dyn TtsDao>> {
        crate::service::domain::senses::mouth_for(ctx, agent_id).await
    }
}

/// 一个 Run 的句读状态（按 `run_id` 隔离：新 Run 的 delta 到来即重建）
struct TurnSpeech {
    run_id: String,
    cutter: SentenceCutter,
    /// 本 turn 内已送 TTS 的句号（1 起；帧的 `sentence` 字段）
    sentence: u32,
}

impl TurnSpeech {
    fn new(run_id: &str, config: VoiceSpeechConfig) -> Self {
        Self {
            run_id: run_id.to_string(),
            cutter: SentenceCutter::new(config),
            sentence: 0,
        }
    }
}

/// 语音下行「口」器官效应器
///
/// `supports = ThinkDelta | VoiceSpeechEnd`；只对 `run.voice_id.is_some()` 的语音
/// Run 生效（非语音 Run 直接 `Ok(())`，不取嘴巴、不发帧）。
pub struct VoiceOutputEffector {
    mouth: Arc<dyn VoiceMouthProvider>,
    ear: Arc<VoiceEarState>,
    /// 阈值覆盖（`None` = 每次现场读 `[voice]` 配置）
    config: Option<VoiceSpeechConfig>,
    /// 当前 turn 的句读状态（`Option`：只跟最近一个语音 Run 走）
    turn: Mutex<Option<TurnSpeech>>,
}

impl VoiceOutputEffector {
    /// 绑定嘴巴端口与耳运行态（帧出口取自当前通话槽位）
    pub fn new(mouth: Arc<dyn VoiceMouthProvider>, ear: Arc<VoiceEarState>) -> Self {
        Self {
            mouth,
            ear,
            config: None,
            turn: Mutex::new(None),
        }
    }

    /// 显式指定句读阈值（不指定则读 `[voice]` 配置）
    pub fn with_config(mut self, config: VoiceSpeechConfig) -> Self {
        self.config = Some(config);
        self
    }

    fn config(&self) -> VoiceSpeechConfig {
        match &self.config {
            Some(config) => config.clone(),
            None => VoiceSpeechConfig::resolve(),
        }
    }

    /// 当前通话的文本帧出口（槽位被新通话顶替 / 未连接 ⇒ `None`，不发帧）
    fn sink_for(&self, voice_id: &str) -> Option<Arc<dyn CallFrameSink>> {
        let slot = self.ear.current()?;
        if slot.voice_id() != voice_id {
            return None;
        }
        slot.sink()
    }

    /// 一条 `ThinkDelta`：只取 `content`（`reasoning` 不念），切出整句逐句送 TTS
    async fn on_delta(&self, run: &SomaRun, voice_id: &str, content: &str) -> Result<()> {
        if content.is_empty() {
            return Ok(());
        }
        let ready: Vec<(u32, String)> = {
            let mut guard = self.turn.lock().unwrap_or_else(|e| e.into_inner());
            let replace = guard.as_ref().is_none_or(|turn| turn.run_id != run.run_id);
            if replace {
                // 新 Run（barge-in 后重投 / 下一 turn）：句读缓冲重建，旧 turn 的残句作废
                *guard = Some(TurnSpeech::new(&run.run_id, self.config()));
            }
            let turn = guard.as_mut().expect("上面刚保证了 Some");
            let mut ready = Vec::new();
            for sentence in turn.cutter.push(content) {
                turn.sentence += 1;
                ready.push((turn.sentence, sentence));
            }
            ready
        };
        for (sentence_no, text) in ready {
            self.speak(run, voice_id, sentence_no, &text).await?;
        }
        Ok(())
    }

    /// 思考流结束：冲尾句（没有句末标点的最后半句也要念）
    async fn on_end(&self, run: &SomaRun, voice_id: &str) -> Result<()> {
        let tail: Option<(u32, String)> = {
            let mut guard = self.turn.lock().unwrap_or_else(|e| e.into_inner());
            let is_mine = guard.as_ref().is_some_and(|turn| turn.run_id == run.run_id);
            if is_mine {
                let mut turn = guard.take().expect("is_mine 已判 Some");
                turn.cutter.flush().map(|text| {
                    turn.sentence += 1;
                    (turn.sentence, text)
                })
            } else {
                // 收尾边界到了，本 Run 却一条正文增量都没来过（口器官没有 turn
                // 可冲）——此前这里静默返回 Ok，是「有回复文字、没声音」查不出来的
                // 放大器。留一条 warn 让这种失配可观测（非每句噪音：每 Run 至多一条）。
                crate::log_warn!(
                    &run.ctx,
                    "voice_output_speech_end_no_turn",
                    agent_id = %run.agent_id,
                    run_id = %run.run_id,
                    voice_id = %voice_id,
                    "语音收尾边界到达但本 Run 未收到任何正文增量（口器官无句可冲）"
                );
                None
            }
        };
        if let Some((sentence_no, text)) = tail {
            self.speak(run, voice_id, sentence_no, &text).await?;
        }
        Ok(())
    }

    /// 朗读一句：取嘴巴 → `synthesize_stream`（逐块）→ 每块一帧送出去
    async fn speak(
        &self,
        run: &SomaRun,
        voice_id: &str,
        sentence_no: u32,
        text: &str,
    ) -> Result<()> {
        let Some(sink) = self.sink_for(voice_id) else {
            // 没有在途通话 / WS 未连上（sink 未注入）：不合成，不花钱
            crate::log_debug!(
                &run.ctx,
                "voice_output_no_sink",
                agent_id = %run.agent_id,
                voice_id = %voice_id,
                sentence = sentence_no,
                "语音下行跳过：没有可视帧出口（WS 未连接或通话已结束）"
            );
            return Ok(());
        };
        let cancel = run.cancel_token();
        if cancel.is_cancelled() {
            return Ok(());
        }
        let dao = match self.mouth.mouth(run.ctx.clone(), &run.agent_id).await {
            Ok(dao) => dao,
            Err(error) => {
                crate::log_warn!(
                    &run.ctx,
                    "voice_output_mouth_unavailable",
                    agent_id = %run.agent_id,
                    voice_id = %voice_id,
                    sentence = sentence_no,
                    err = %error,
                    "语音下行跳过：嘴巴（TTS）不可用"
                );
                return Ok(());
            }
        };
        let mut chunks = match dao.synthesize_stream(run.ctx.clone(), text).await {
            Ok(chunks) => chunks,
            Err(error) => {
                crate::log_warn!(
                    &run.ctx,
                    "voice_output_synthesize_failed",
                    agent_id = %run.agent_id,
                    voice_id = %voice_id,
                    sentence = sentence_no,
                    err = %error,
                    "语音下行合成失败（不重试）"
                );
                return Ok(());
            }
        };
        loop {
            let item = tokio::select! {
                biased;
                // barge-in：取消令牌翻位 ⇒ 立刻停嘴（剩余块不再消费、不冲尾句）
                _ = cancel.cancelled() => {
                    crate::log_info!(
                        &run.ctx,
                        "voice_output_cancelled",
                        agent_id = %run.agent_id,
                        voice_id = %voice_id,
                        sentence = sentence_no,
                        "语音下行被取消（barge-in）：停止播报当前句"
                    );
                    return Ok(());
                }
                item = chunks.next() => item,
            };
            let Some(item) = item else { break };
            match item {
                Ok(chunk) => {
                    let frame = speech_frame(sentence_no, &chunk);
                    let is_last = chunk.last;
                    if let Err(error) = sink.send_text(frame).await {
                        crate::log_warn!(
                            &run.ctx,
                            "voice_output_frame_send_failed",
                            agent_id = %run.agent_id,
                            voice_id = %voice_id,
                            sentence = sentence_no,
                            err = %error,
                            "语音下行帧发送失败（写端已关，仅留痕不重试）"
                        );
                        return Ok(());
                    }
                    // 终结帧（`last=true`）已转发：本句结束。不依赖流实现随后 self-close
                    //（契约上它该结束，但提早收手不会丢内容：终结帧本就是最后一块）。
                    if is_last {
                        break;
                    }
                }
                Err(error) => {
                    crate::log_warn!(
                        &run.ctx,
                        "voice_output_stream_failed",
                        agent_id = %run.agent_id,
                        voice_id = %voice_id,
                        sentence = sentence_no,
                        err = %error,
                        "语音下行 TTS 流内错误，结束本句"
                    );
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Effector<OrganismAction> for VoiceOutputEffector {
    fn name(&self) -> &str {
        "voice-output-effector"
    }

    fn supports(&self, action: &OrganismAction) -> bool {
        matches!(
            action,
            OrganismAction::ThinkDelta { .. } | OrganismAction::VoiceSpeechEnd { .. }
        )
    }

    async fn execute(&self, run: &SomaRun, action: OrganismAction) -> Result<()> {
        // 非语音 Run：一个字都不念（不取嘴巴、不发帧、不建句读状态）
        let Some(voice_id) = run.voice_id.clone() else {
            return Ok(());
        };
        match action {
            OrganismAction::ThinkDelta { content, .. } => {
                self.on_delta(run, &voice_id, &content).await
            }
            OrganismAction::VoiceSpeechEnd { voice_id: ended_id } => {
                if ended_id != voice_id {
                    return Ok(());
                }
                self.on_end(run, &voice_id).await
            }
            _ => Ok(()),
        }
    }
}

/// 一块音频 → 一帧 WS 文本帧（`audio` / `seq` / `last` 与既有 SSE 契约逐字对齐）
///
/// `kind = "speech"` 是通话 WS 的下行语音帧类型；既有前端 `parse_transcript_frame`
/// 只认 `kind == "transcript"`，其它 kind 返回 `None` 被忽略（对齐播放是后续）。
fn speech_frame(sentence: u32, chunk: &AudioChunk) -> String {
    let payload = serde_json::json!({
        "kind": "speech",
        "sentence": sentence,
        "audio": base64::engine::general_purpose::STANDARD.encode(&chunk.bytes),
        "seq": chunk.seq,
        "last": chunk.last,
    });
    payload.to_string()
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;
