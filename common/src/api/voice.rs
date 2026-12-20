//! 语音播报契约：speech 分段、静默判据与纯函数编排。
//!
//! 设计口径（《语音五官二期技术设计 v2.0》§三）：语音判据是「句读 + 静默」——
//! ① 成句 ② 有前因后果 ③ **任何预计超 2 秒的静默必须有新一段 speech 补上**。
//! 本模块把「预计静默」落成时间轴上的一个可计算量：相邻两段的 gap 不得超过
//! [`MAX_SILENCE_GAP_MS`]，超了就由 [`fill_gaps`] 插 filler 段。
//!
//! 三条硬约束（红线）：
//!
//! 1. **零 IO**：只做纯计算。时钟一律由调用方以 `now_ms` 注入
//!    （[`plan_speech`] / [`fill_gaps`]），函数体内不取时——否则判据无法离线断言。
//! 2. **不做正文搬运**：TTS 只念 speech、不念 message。某段 text 若退化成
//!    message 全文的逐字复制，[`SpeechTimeline::validate_against_message`] 报
//!    [`SpeechViolation::DuplicatedMessage`]。
//! 3. **不携带音频字节**：本层只有文本与时间戳；音频字节走 adapter 出站层。

use ai_orz_macros::Params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 朗读速率估算（字符/秒）。
///
/// 只用于「预计静默」判定（把字数折算成毫秒），**不用于真实播放计时**——
/// 真实时长由 TTS 音频流决定，这里算的是「人要把这段念完大约多久」的估算。
pub const SPEECH_CHARS_PER_SEC: u32 = 5;

/// 相邻两段之间允许的最大静默（毫秒）。
///
/// 判据是「超」不是「达」：gap 恰好等于本值仍然合规
/// （[`SpeechTimeline::validate`] 只在 `gap > MAX_SILENCE_GAP_MS` 时报错）。
pub const MAX_SILENCE_GAP_MS: u32 = 2_000;

/// 单轮 speech 的总字数上限（防失控截断）。
///
/// 这不是长度判据——判据是句读与静默；本值只兜底「模型把 message 整段复制」
/// 的失控场景。[`plan_speech`] 在超限处截断，[`SpeechTimeline::validate`]
/// 对超限时间轴报 [`SpeechViolation::TooLong`]。
pub const MAX_SPEECH_CHARS: usize = 2_000;

/// [`SpeechTimeline::validate_against_message`] 的免责长度：不超过该字数时不判「复制正文」。
///
/// 日常说话本来就会与正文重合（「好的」「收到，我马上办」），逐字相同也不算违约；
/// 只有成段重合才说明大脑没做口语化改写。
const MESSAGE_COPY_MIN_CHARS: usize = 80;

/// 补白文案：静默超限时插入，不是实质内容（设计 §五 拍 3：filler 要短、要像人）。
const FILLER_TEXT: &str = "嗯，我看下";

/// 是否句末标点：中英文句号 / 叹号 / 问号 / 分号与换行。
///
/// 字符集合逐字取自设计定稿（`。！？；.!?;` 与换行）。
///
/// **逗号不是切分点**——句中停顿由标点自身承担，切碎会让朗读断在气口上。
///
/// 已知取舍：英文句号同时是小数点与域名分隔符，`1.5 秒` 会被切成 `1.` / `5 秒`。
/// 这里**不加数字启发式**——那需要先定义「什么算数字」，而判据没给这个定义；
/// 若要收窄，属设计层改判据，不在实现层私自加特例。
fn is_terminal_punct(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '；' | '.' | '!' | '?' | ';' | '\n')
}

/// 时间轴上的一段 speech。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpeechSegment {
    /// 要念的文本（已是可朗读形态）
    pub text: String,
    /// 这一段**开始**的时刻（毫秒，进程统一时钟）
    pub at_ms: i64,
    /// 是否是 filler（「嗯，我看下」这类补白，不是实质内容）
    pub filler: bool,
}

/// 一轮播报的时间轴：按 `at_ms` 升序排列的段序列。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpeechTimeline {
    /// 按时间顺序排列的段；播放层按序朗读，`at_ms` 决定何时开口
    pub segments: Vec<SpeechSegment>,
}

/// TTS 音频块：流式响应解码后的一帧（**前后端共享的播放单元契约**）。
///
/// 为什么放在 common 而不是 adapter 出站层：前端 `frontend/` 只依赖 `common`、
/// 不依赖主 crate，播放队列要装的必须是后端真正产出的那个类型；若让前端镜像出
/// 一份同形结构，两处会独立演化，且无法断言「前端消费的就是后端产出的那一个」。
/// 出站层 `src/pkg/adapter/audio.rs` 以 `pub use` 复用本定义，既有签名与调用点零改动。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioChunk {
    /// 解码后的音频字节（终结帧为空）
    pub bytes: Vec<u8>,
    /// 流内序号
    ///
    /// codec 的 `decode_tts_chunk` 是纯函数、不持有跨调用状态，故它填 `0` 占位；
    /// **真实序号由协议层（`pkg::provider::audio::synthesize`）按流序重编**，
    /// 消费方不可假设 `seq == 0`。
    pub seq: u32,
    /// 是否为流终结帧（为真时 `bytes` 为空，只作流结束标志，**不入队播放**）
    pub last: bool,
}

/// 一条 speech 判据被违反的具体形态。
///
/// 刻意做成枚举而不是字符串错误：字符串错误无法被测试逐条区分，
/// 也就无法回答「这条判据到底有没有守住」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SpeechViolation {
    /// 存在空段（`text` 去掉首尾空白后为空）
    EmptySegment,
    /// 总字数超过 [`MAX_SPEECH_CHARS`]
    TooLong,
    /// 相邻两段之间的静默超过 [`MAX_SILENCE_GAP_MS`]
    SilenceTooLong {
        /// 超限静默的**后一段**索引（0 基）
        at_index: usize,
        /// 实测静默（毫秒）
        gap_ms: i64,
    },
    /// 某段 `text` 与 message 全文逐字相同：speech 退化成了正文复制
    DuplicatedMessage,
}

impl SpeechTimeline {
    /// 单段的预计朗读时长（毫秒）。
    ///
    /// 按 [`SPEECH_CHARS_PER_SEC`] 折算并向上取整到毫秒；空段为 0。
    /// 这是设计定稿的关联函数签名（v2.0 §3.2）：段级时长由时间轴统一口径提供，
    /// 段的 gap 计算与总时长估算共用同一个换算。
    pub fn est_duration_ms(seg: &SpeechSegment) -> u32 {
        let chars = seg.text.chars().count() as u64;
        let ms = chars
            .saturating_mul(1_000)
            .div_ceil(u64::from(SPEECH_CHARS_PER_SEC));
        u32::try_from(ms).unwrap_or(u32::MAX)
    }

    /// 第 `i` 段**开始前**那一段静默的时长（毫秒）；负值归零。
    ///
    /// `i == 0`（首段之前没有「上一段」）或 `i` 越界时返回 `None`。
    pub fn gap_ms(&self, i: usize) -> Option<i64> {
        if i == 0 {
            return None;
        }
        let prev_end = self.end_ms(i - 1)?;
        let cur = self.segments.get(i)?;
        Some((cur.at_ms - prev_end).max(0))
    }

    /// 静默 / 空段 / 总字数三项判据校验。
    ///
    /// **不含**「不得复制 message」那一条：它需要 message 原文，
    /// 由 [`Self::validate_against_message`] 承担。
    pub fn validate(&self) -> Result<(), SpeechViolation> {
        let mut total_chars = 0usize;
        for seg in &self.segments {
            if seg.text.trim().is_empty() {
                return Err(SpeechViolation::EmptySegment);
            }
            total_chars = total_chars.saturating_add(seg.text.chars().count());
        }
        if total_chars > MAX_SPEECH_CHARS {
            return Err(SpeechViolation::TooLong);
        }
        for i in 1..self.segments.len() {
            let Some(gap) = self.gap_ms(i) else {
                continue;
            };
            if gap > i64::from(MAX_SILENCE_GAP_MS) {
                return Err(SpeechViolation::SilenceTooLong {
                    at_index: i,
                    gap_ms: gap,
                });
            }
        }
        Ok(())
    }

    /// 在 [`Self::validate`] 之上追加「speech 不得退化成 message 逐字复制」。
    ///
    /// 这是红线「大脑是唯一作者：TTS 只念 speech 不念 message」的唯一可测落点。
    /// 免责长度见 [`MESSAGE_COPY_MIN_CHARS`]：短句重合是正常说话，成段重合才是违约。
    pub fn validate_against_message(&self, message: &str) -> Result<(), SpeechViolation> {
        self.validate()?;
        if message.chars().count() <= MESSAGE_COPY_MIN_CHARS {
            return Ok(());
        }
        if self.segments.iter().any(|seg| seg.text == message) {
            return Err(SpeechViolation::DuplicatedMessage);
        }
        Ok(())
    }

    /// 第 `i` 段的结束时刻（`at_ms` + 预计朗读时长）；越界返回 `None`。
    fn end_ms(&self, i: usize) -> Option<i64> {
        let seg = self.segments.get(i)?;
        Some(
            seg.at_ms
                .saturating_add(i64::from(Self::est_duration_ms(seg))),
        )
    }
}

/// filler 单段的预计朗读时长（毫秒）：补白收敛的最小步长。
fn filler_duration_ms() -> u32 {
    SpeechTimeline::est_duration_ms(&SpeechSegment {
        text: FILLER_TEXT.to_string(),
        at_ms: 0,
        filler: true,
    })
}

/// 把一段 message 切成可朗读的 speech 时间轴（纯函数）。
///
/// 切分点：中英文句末标点（`。！？；.!?;` 与换行），**不在逗号处切碎**。
/// 切完按 [`SPEECH_CHARS_PER_SEC`] 顺序排时间，再调 [`fill_gaps`] 补 filler。
///
/// 时钟由调用方注入：`now_ms` 是第一段的 `at_ms`，函数体内**不读时钟**
/// （否则判据无法离线断言，测试就要 mock 全局时钟）。
///
/// 总字数超过 [`MAX_SPEECH_CHARS`] 时截断（防失控），因此产出必然满足
/// [`SpeechTimeline::validate`] 的空段 / 长度 / 静默三项判据。
pub fn plan_speech(message: &str, now_ms: i64) -> SpeechTimeline {
    let mut timeline = SpeechTimeline {
        segments: Vec::new(),
    };
    let mut cursor = now_ms;
    for text in collect_speakable(message) {
        let seg = SpeechSegment {
            text,
            at_ms: cursor,
            filler: false,
        };
        cursor = cursor.saturating_add(i64::from(SpeechTimeline::est_duration_ms(&seg)));
        timeline.segments.push(seg);
    }
    fill_gaps(&mut timeline, now_ms);
    timeline
}

/// 在静默超限处插入 filler 段（就地修改）。
///
/// 判定与 [`SpeechTimeline::validate`] 同一口径：`gap > MAX_SILENCE_GAP_MS` 才插，
/// gap 恰好 2000ms 不插。
///
/// `now_ms` 是补白的**下界**：filler 的 `at_ms` 不早于它——已经过去的时刻不补声音。
/// 由此派生一条必然结论：若某段空洞连落脚处都不剩（`max(prev_end, now_ms) >= 下一段 at_ms`），
/// 说明这段静默已整体落在 `now_ms` 之前、或恰在此刻结束，**无从补起**，跳过它。
/// 这种空洞会留在时间轴上并被 [`SpeechTimeline::validate`] 如实报出——它是「过去已发生、
/// 不可追补」的事实，不是补白失败。
///
/// ⚠️ 调用方须知：若 `now_ms > prev_end + MAX_SILENCE_GAP_MS`，第二段 filler 之前那段间距
/// 本身已超限，而它落在 `now_ms` 之前、按上述规则不许补 ⇒ 该洞**数学上补不满**，
/// `validate()` 必然仍报 `SilenceTooLong`。接线方（V4）拿真实时钟调用时必须把它当
/// 「历史静默」处理，不得当补白故障；要彻底消掉这个窗口，应在 `plan_speech` 当轮
/// 立即补白，而不是事后延迟补。
///
/// # 收敛性：每插一段，被补的 gap 严格下降 `step`
///
/// 记 `step = filler_duration_ms() > 0`（`step == 0` 时函数一开始就返回），
/// `anchor_k` 为同一空洞里第 k 段 filler 的 `at_ms`：
///
/// - 首段锚在 `anchor_1 = max(prev_end, now_ms)`，且经门判定 `anchor_1 < cur_at` 才插；
/// - 插入后推进 `i`，下一轮的 `prev_end` 变成该 filler 的结束时刻 `anchor_1 + step`，
///   而 `anchor_1 >= now_ms` ⇒ `anchor_1 + step > now_ms`，故下一段锚在
///   `anchor_2 = anchor_1 + step`，依此类推 `anchor_k = anchor_1 + (k-1) * step`；
/// - 于是同一空洞里第 k 段 filler 之后剩余 `gap = cur_at - (anchor_1 + (k-1) * step + step)`，
///   **每插一段严格减少 `step` 毫秒**；门判定 `anchor >= cur_at` 保证锚点一旦追上 `cur_at` 立即停手。
///
/// 单洞插入次数 ≤ `⌈(cur_at - anchor_1) / step⌉`，`i` 每轮必 +1（插或不插），
/// 故总轮次 ≤ `段数 + 段跨度 / step`，**有限**。
///
/// 反面：**绝不可写成「插入后不推进 i」**——那正是缺陷形态：当 `now_ms` 晚于 `prev_end`
/// 超过 `MAX_SILENCE_GAP_MS` 时，每轮锚点都被 `max(now_ms)` 钳到同一时刻，`gap_ms(i)`
/// 恒定不变，插入次数无上界（实测 200001 次插入仍未收敛）。守卫见
/// `fill_gaps_terminates_when_now_ms_is_far_ahead`。
pub fn fill_gaps(timeline: &mut SpeechTimeline, now_ms: i64) {
    let step = i64::from(filler_duration_ms());
    if step <= 0 {
        // FILLER_TEXT 为空会让补白不收敛；此处直接放弃，绝不进入死循环。
        return;
    }

    let max_gap = i64::from(MAX_SILENCE_GAP_MS);
    let mut i = 1;
    while i < timeline.segments.len() {
        let Some(gap) = timeline.gap_ms(i) else {
            i += 1;
            continue;
        };
        if gap <= max_gap {
            i += 1;
            continue;
        }
        let prev_end = timeline
            .end_ms(i - 1)
            .expect("i >= 1 且 i < len 时前一段必然存在");
        let cur_at = timeline.segments[i].at_ms;
        let anchor = prev_end.max(now_ms);
        if anchor >= cur_at {
            // 这段静默已整体过去（或此刻恰好结束），补白无处落脚。
            // 跳过而不是硬插：硬插会插到下一段之后，既破坏时间轴升序，又原地重试不收敛。
            i += 1;
            continue;
        }
        timeline.segments.insert(
            i,
            SpeechSegment {
                text: FILLER_TEXT.to_string(),
                at_ms: anchor,
                filler: true,
            },
        );
        // 推进 i：新 filler 的结束时刻成为下一次插入的下界（收敛性论证见上方文档）。
        i += 1;
    }
}

/// 按句末标点切出可朗读文本，并在 [`MAX_SPEECH_CHARS`] 处截断。
fn collect_speakable(message: &str) -> Vec<String> {
    let mut texts: Vec<String> = Vec::new();
    let mut consumed = 0usize;
    for piece in message.split_inclusive(is_terminal_punct) {
        let text = piece.trim();
        if text.is_empty() {
            continue;
        }
        let chars = text.chars().count();
        if consumed.saturating_add(chars) <= MAX_SPEECH_CHARS {
            texts.push(text.to_string());
            consumed += chars;
            continue;
        }
        // 防失控截断：只保留还装得下的字数，之后的整段丢弃。
        let room = MAX_SPEECH_CHARS - consumed;
        if room > 0 {
            texts.push(text.chars().take(room).collect());
        }
        break;
    }
    texts
}

/// 耳朵工具请求：用 Agent 的耳朵转写一段音频附件或音频产物。
///
/// `attachment_id` / `artifact_id` 二选一（资源引用里的 id）；`agent_id` 供前端等
/// 非 Agent 调用方显式指定使用哪个 Agent 的耳朵，Agent 工具调用省略即用调用者自身。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Params)]
pub struct ListenAudioRequest {
    /// 音频附件 ID（`attachment:<id>` 引用中的 id）；与 `artifact_id` 二选一。
    #[serde(default)]
    pub attachment_id: Option<String>,
    /// 音频产物 ID（`artifact:<id>` 引用中的 id）；与 `attachment_id` 二选一。
    #[serde(default)]
    pub artifact_id: Option<String>,
    /// 指定使用哪个 Agent 的耳朵（可选；Agent 工具调用省略，默认用调用者自身）。
    #[serde(default)]
    pub agent_id: Option<String>,
    /// 是否强制重新转写（默认 false = 已有转写直接复用，跳过 ASR）。
    ///
    /// 目标的 `description` 已带转写（附件 `description_source='asr'` / 产物含
    /// `[语音转写]` 段）时，工具默认直接返回缓存文本，不再调用耳朵——避免意图
    /// 阶段与正式唤醒阶段对同一段音频重复 ASR。确实转写不准、想换模型/重听时
    /// 才传 `true`。
    #[serde(default)]
    pub force: Option<bool>,
}

/// 耳朵工具响应：转写文本与摘要回写结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListenAudioResponse {
    /// 完整转写文本。
    pub text: String,
    /// 上游分句。
    pub sentences: Vec<String>,
    /// 转写是否已同步写入附件/产物的 `description`（附件来源标为 `asr`）。
    pub description_updated: bool,
}

/// 嘴巴工具请求：把一段文本合成为音频附件。
///
/// `agent_id` 供前端等非 Agent 调用方显式指定使用哪个 Agent 的嘴巴（含其音色档位），
/// Agent 工具调用省略即用调用者自身。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Params)]
pub struct SpeakTextRequest {
    /// 要朗读的文本。
    pub text: String,
    /// 指定使用哪个 Agent 的嘴巴（可选；Agent 工具调用省略，默认用调用者自身）。
    #[serde(default)]
    pub agent_id: Option<String>,
}

/// 嘴巴工具响应：生成的音频附件信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpeakTextResponse {
    /// 生成的音频附件 ID。
    pub attachment_id: String,
    /// 附件文件名。
    pub name: String,
    /// MIME 类型（当前 TTS 输出固定 `audio/mpeg`）。
    pub mime_type: String,
    /// 音频字节数。
    pub size: u64,
    /// 可直接写进消息/产物正文的 Markdown 附件引用 `[name](attachment:id)`。
    pub reference: String,
}

#[cfg(test)]
#[path = "voice_test.rs"]
mod voice_tests;
