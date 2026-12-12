//! TTS 流的消费编排：**帧 → 队列 → 播放**（纯逻辑 + 一处薄驱动）
//!
//! # 为什么要单独一层
//!
//! [`PlayQueue`] 只管「排队」，[`Player`] 只管「喂浏览器」，但两者之间还需要一个
//! **编排者**回答三个问题：
//!
//! 1. 收到一帧，该不该入队？（终结帧拒收 ⇒ 这条流说完了）
//! 2. 入队之后要不要立刻起播？（队列由空转非空 ⇒ 起播，不能干等下一帧）
//! 3. 播完一块之后要不要接着播？（队列还有块 ⇒ 连播，否则停下来并告知「播完了」）
//!
//! 这三条都是**可判定的逻辑**，不该埋在 `wasm` 闭包里。放进本文件的
//! [`PlaybackDriver`]，host 上就能单测；[`Player`] 只被当作被驱动方。
//!
//! # 「真的播了」的判据落在哪（AC-F2）
//!
//! 验收要的不是「代码写了」，而是两件可断言的事：
//!
//! - **入队 N 块 → 出队序列 == 入队序列**（顺序不丢不重）；
//! - **`last == true` 的终结帧被 `PlayQueue::push` 拒收**（返回 `false`）。
//!
//! 这两条在 [`PlaybackDriver`] 上以纯逻辑形式成立（见本文件 `tests`），不依赖
//! `decodeAudioData` 是否真跑通——后者在 host 上必然 panic（`web_sys` 限制）。
//! 驱动层再调 [`Player::play_next`]，那一层由 `runtime::Player` 承担。

use common::api::voice::AudioChunk;

use super::player::PlayQueue;

/// 一次「喂帧」的结果：让调用方（UI / 驱动循环）知道该做什么，而不是自己去推断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedOutcome {
    /// 已入队，且此前队列是空的 ⇒ **应当立刻起播**
    EnqueuedAndShouldStart,
    /// 已入队，队列此前非空 ⇒ 等当前这块播完自然会接上
    Enqueued,
    /// 终结帧：未入队，且这条流到此为止
    StreamEnded,
}

/// 消费编排：持有队列，回答「这帧该怎么办」。
///
/// 刻意**不持有** `Player`：编排要能在 host 上跑单测，而 `Player::new()` 会
/// `new AudioContext()`（host 上 panic）。真正播放在 [`super::runtime`] 侧，
/// 由调用方拿着 [`PlaybackDriver::next_chunk`] 的结果去喂它。
#[derive(Debug, Default)]
pub struct PlaybackDriver {
    queue: PlayQueue,
    /// 本轮的流是否已宣告结束（收到过终结帧）
    stream_ended: bool,
    /// 累计入队块数（观测用：与「真实播出块数」对账能发现静默丢块）
    enqueued: u32,
}

impl PlaybackDriver {
    /// 空编排
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂一帧：**终结帧不入队**，并记下「这条流到头了」。
    ///
    /// 返回值告诉调用方要不要立刻起播，避免「入队了但没人播」这类静默空转。
    pub fn feed(&mut self, chunk: AudioChunk) -> FeedOutcome {
        if chunk.last {
            self.stream_ended = true;
            // 拒收由 PlayQueue 保证（返回 false）；这里同步记账，不重复判 last
            debug_assert!(
                !self.queue.push(chunk),
                "PlayQueue 必须拒收终结帧（契约：last==true 时 bytes 为空）"
            );
            return FeedOutcome::StreamEnded;
        }
        let was_empty = self.queue.is_empty();
        let accepted = self.queue.push(chunk);
        // 非终结帧必然被接收；若没被接收说明契约被破坏，不该静默继续
        debug_assert!(accepted, "非终结帧必须入队成功");
        self.enqueued = self.enqueued.saturating_add(1);
        if was_empty {
            FeedOutcome::EnqueuedAndShouldStart
        } else {
            FeedOutcome::Enqueued
        }
    }

    /// 取下一块交给播放层。返回 `None` 表示队列已空。
    ///
    /// ⚠️ 与 [`Self::feed`] 的 `debug_assert` 呼应：终结帧从未进过队列，
    /// 所以这里取出的块**必然** `last == false`，播放层不需要再判一次。
    pub fn next_chunk(&mut self) -> Option<AudioChunk> {
        let chunk = self.queue.next()?;
        debug_assert!(!chunk.last, "队列里不应出现终结帧");
        Some(chunk)
    }

    /// 还有几块待播
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// 是否已排空且流已结束（⇒ 「这一轮播完了」）
    pub fn is_finished(&self) -> bool {
        self.stream_ended && self.queue.is_empty()
    }

    /// 流是否已宣告结束
    pub fn stream_ended(&self) -> bool {
        self.stream_ended
    }

    /// 累计入队块数
    pub fn enqueued(&self) -> u32 {
        self.enqueued
    }

    /// L0 打断：立刻清空（**不淡出**）。返回丢弃块数供上报。
    ///
    /// 同时清 `stream_ended`：打断后这一轮作废，下一条流要能重新开始，
    /// 否则 `is_finished()` 会立刻为真、UI 误报「播完了」。
    pub fn clear(&mut self) -> usize {
        let dropped = self.queue.clear();
        self.stream_ended = false;
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(seq: u32, marker: u8) -> AudioChunk {
        AudioChunk {
            bytes: vec![marker; 4],
            seq,
            last: false,
        }
    }

    fn terminator(seq: u32) -> AudioChunk {
        AudioChunk {
            bytes: Vec::new(),
            seq,
            last: true,
        }
    }

    /// AC-F2 判据一：入队 N 块 → 出队序列 == 入队序列
    #[test]
    fn f2_dequeue_sequence_equals_enqueue_sequence() {
        let mut driver = PlaybackDriver::new();
        let input = vec![chunk(3, 0x11), chunk(4, 0x22), chunk(5, 0x33)];

        // 第一帧入队时应要求立刻起播（否则会静默空转）
        assert_eq!(
            driver.feed(input[0].clone()),
            FeedOutcome::EnqueuedAndShouldStart
        );
        assert_eq!(driver.feed(input[1].clone()), FeedOutcome::Enqueued);
        assert_eq!(driver.feed(input[2].clone()), FeedOutcome::Enqueued);
        assert_eq!(driver.queued(), 3);

        let mut output = Vec::new();
        while let Some(c) = driver.next_chunk() {
            output.push(c);
        }
        assert_eq!(output, input, "出队序列必须与入队序列逐块相等");
        assert_eq!(driver.queued(), 0);
        assert_eq!(driver.enqueued(), 3);
    }

    /// AC-F2 判据二：`last == true` 的终结帧被拒收，队列不增长
    #[test]
    fn f2_terminator_is_rejected_and_not_queued() {
        let mut driver = PlaybackDriver::new();
        assert_eq!(
            driver.feed(chunk(0, 1)),
            FeedOutcome::EnqueuedAndShouldStart
        );
        assert_eq!(driver.queued(), 1);

        assert_eq!(driver.feed(terminator(1)), FeedOutcome::StreamEnded);

        assert_eq!(driver.queued(), 1, "终结帧不得让队列变长");
        assert!(driver.stream_ended(), "终结帧必须让编排知道流已结束");
        assert!(driver.enqueued() == 1, "终结帧不计入入队块数");
    }

    /// 「播完了」的判定必须是「流结束 **且** 队列空」，两者缺一都不算
    #[test]
    fn is_finished_requires_both_stream_end_and_empty_queue() {
        let mut driver = PlaybackDriver::new();
        assert!(!driver.is_finished(), "刚开始什么都不算完成");

        driver.feed(chunk(0, 1));
        assert!(!driver.is_finished(), "还有块没播不算完成");

        driver.feed(terminator(1));
        assert!(!driver.is_finished(), "队列非空仍不算完成");

        let _ = driver.next_chunk();
        assert!(driver.is_finished(), "流结束且队列空 ⇒ 这一轮播完了");
    }

    /// 中断清空：块数归零、`next_chunk` 取不到、且不再误判「播完了」
    #[test]
    fn clear_drops_queued_chunks_and_resets_finished_flag() {
        let mut driver = PlaybackDriver::new();
        driver.feed(chunk(0, 1));
        driver.feed(chunk(1, 2));
        driver.feed(terminator(2));
        assert_eq!(driver.queued(), 2);

        let dropped = driver.clear();
        assert_eq!(dropped, 2, "应如实报告丢弃了 2 块");
        assert_eq!(driver.queued(), 0);
        assert!(driver.next_chunk().is_none());
        assert!(!driver.is_finished(), "打断后不得残留「播完了」");
        assert!(!driver.stream_ended());
    }

    /// 多帧交错：终结帧之后再来新流，编排必须能重新工作（不是一次性）
    #[test]
    fn new_stream_after_terminator_works_again() {
        let mut driver = PlaybackDriver::new();
        driver.feed(chunk(0, 1));
        driver.feed(terminator(1));
        let _ = driver.next_chunk();
        assert!(driver.is_finished());

        // 第二条流
        assert_eq!(
            driver.feed(chunk(0, 9)),
            FeedOutcome::EnqueuedAndShouldStart,
            "新一轮第一帧同样要求立刻起播"
        );
        assert!(!driver.is_finished());
        assert_eq!(driver.next_chunk().map(|c| c.bytes), Some(vec![9u8; 4]));
    }

    /// 空帧（bytes 为空但 last == false）在编排层被照常入队——
    /// 是否该拒它属于上游契约（终结帧才空），不在这一层私自加规则。
    #[test]
    fn empty_non_terminal_chunk_is_still_queued() {
        let mut driver = PlaybackDriver::new();
        let odd = AudioChunk {
            bytes: Vec::new(),
            seq: 0,
            last: false,
        };
        assert_eq!(driver.feed(odd), FeedOutcome::EnqueuedAndShouldStart);
        assert_eq!(driver.queued(), 1);
    }
}
