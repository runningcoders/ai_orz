//! 播放队列：**纯数据结构 + 一层薄薄的浏览器驱动**
//!
//! # 分层（判据 P1/P2/P8 的结构前提）
//!
//! ```text
//! PlayQueue        ← 纯 VecDeque<AudioChunk>，host 上就能单测
//!   └─ Player      ← 只有它碰 AudioContext / AudioBufferSourceNode
//! ```
//!
//! 队列本身**不知道浏览器存在**：`push` / `next` / `len` / `clear` 全是容器语义，
//! 断言「出队序列 == 入队序列」不需要任何音频设备。
//!
//! # 播放单元来自哪
//!
//! [`AudioChunk`] 直接 `use common::api::voice::AudioChunk` —— 与后端
//! `src/pkg/adapter/audio.rs` 是**同一个类型**（adapter 侧已改 `pub use` 保签名），
//! 不是前端镜像。红线 3 由此在类型层面成立：前端消费的就是 V2 产出的那一个。
//!
//! # 终结帧为什么不入队
//!
//! `AudioChunk.last == true` 时 `bytes` 必为空（契约保证），它只表达「这条流说完了」。
//! 若把空字节块塞进队列，驱动层会为一个没有内容的 buffer 建 source node，
//! 在链尾多出一次无谓的 `onended`——队列长度也会比真实语音块多 1，
//! 让「还剩几块」这类观测全错。因此 [`PlayQueue::push`] 直接拒绝它，返回 `false`。
//!
//! # clear() 为什么不做淡出
//!
//! 淡出会被人耳感知成「还在说」——而 L0 打断要的正是「立刻断」。所以
//! [`Player::clear`] 就是 `stop()` 一步到位：`stop()` 是同步的、无过渡的。
//! 设计文档 §5「不留尾音」即此。

use std::collections::VecDeque;

use common::api::voice::AudioChunk;

/// 播放队列（纯数据结构，零浏览器依赖）
#[derive(Debug, Default)]
pub struct PlayQueue {
    items: VecDeque<AudioChunk>,
}

impl PlayQueue {
    /// 空队列
    pub fn new() -> Self {
        Self::default()
    }

    /// 入队一块。
    ///
    /// 返回 `false` 表示这一块**没有入队**：只有终结帧（`last == true`）会被拒。
    /// 调用方可用返回值判断「这条流到头了」，不必自己去查 `last`。
    pub fn push(&mut self, chunk: AudioChunk) -> bool {
        if chunk.last {
            return false;
        }
        self.items.push_back(chunk);
        true
    }

    /// 取下一块（队首出队）。空队列返回 `None`。
    pub fn next(&mut self) -> Option<AudioChunk> {
        self.items.pop_front()
    }

    /// 当前排队块数
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 是否已排空
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 清空（打断时用）。返回被丢弃的块数，便于上报「这次打断吞掉了几块语音」。
    pub fn clear(&mut self) -> usize {
        let dropped = self.items.len();
        self.items.clear();
        dropped
    }

    /// 只看队首不取出（驱动层排下一块前判断用）
    pub fn peek(&self) -> Option<&AudioChunk> {
        self.items.front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一块非终结音频。`seq` 故意不用 0 起：契约明确「不可假设 seq == 0」，
    /// 测试也跟着不假设，免得哪天队列偷偷依赖了序号连续性。
    fn chunk(seq: u32, marker: u8) -> AudioChunk {
        AudioChunk {
            bytes: vec![marker; 4],
            seq,
            last: false,
        }
    }

    /// 造终结帧：契约规定 `bytes` 为空
    fn terminator(seq: u32) -> AudioChunk {
        AudioChunk {
            bytes: Vec::new(),
            seq,
            last: true,
        }
    }

    /// 判据 P1：入队 3 块 → 出队序列 == 入队序列。
    ///
    /// 断言的是**出队序列**（纯数据结构语义），不涉及任何「播放了没有」——
    /// 后者需要真实音频设备，属判据 P8 明确排除的范围。
    #[test]
    fn p1_dequeue_order_equals_enqueue_order() {
        let mut q = PlayQueue::new();
        let input = vec![chunk(7, 0xAA), chunk(8, 0xBB), chunk(9, 0xCC)];
        for c in &input {
            assert!(q.push(c.clone()));
        }
        assert_eq!(q.len(), 3);

        let mut output = Vec::new();
        while let Some(c) = q.next() {
            output.push(c);
        }
        assert_eq!(output, input, "出队序列必须与入队序列逐块相等");
        assert!(q.is_empty(), "取完后队列应为空");
    }

    /// 判据 P2：真的清空。两个**独立**断言，不用「差集为空」这种绕法。
    #[test]
    fn p2_clear_empties_queue_len_and_next() {
        let mut q = PlayQueue::new();
        for c in [chunk(0, 1), chunk(1, 2), chunk(2, 3)] {
            q.push(c);
        }
        // 播放到第 2 块：取走一块，队列里还剩 2 块，正在播的那块在驱动层（不在队列里）
        let playing = q.next().expect("第 1 块应能取出");
        assert_eq!(playing.seq, 0);
        assert_eq!(q.len(), 2, "取走 1 块后应剩 2 块");

        let dropped = q.clear();

        // ① 长度归零
        assert_eq!(q.len(), 0, "clear() 后 len() 必须为 0");
        // ② 后续 next() 返回 None
        assert!(q.next().is_none(), "clear() 后 next() 必须返回 None");
        // 附带：返回值如实报告丢弃块数（用于打断上报，不是判据本身）
        assert_eq!(dropped, 2, "clear() 应报告丢弃了 2 块");
    }

    /// 终结帧不入队：它不是可播放内容，只表示流结束。
    #[test]
    fn terminator_is_rejected_and_does_not_grow_queue() {
        let mut q = PlayQueue::new();
        assert!(q.push(chunk(0, 1)));
        assert_eq!(q.len(), 1);
        assert!(!q.push(terminator(1)), "终结帧必须被拒绝入队（返回 false）");
        assert_eq!(q.len(), 1, "终结帧不得让队列变长");
        assert!(q.peek().is_some_and(|c| !c.last));
    }

    /// 空队列上的 clear() 是幂等的：总线里打断可能连环触发，不能因此出错或负数。
    #[test]
    fn clear_on_empty_queue_is_idempotent() {
        let mut q = PlayQueue::new();
        assert_eq!(q.clear(), 0);
        assert_eq!(q.clear(), 0);
        assert_eq!(q.len(), 0);
        assert!(q.next().is_none());
    }
}
