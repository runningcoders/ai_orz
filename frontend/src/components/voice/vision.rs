//! 视觉帧协议与抽帧调度（**纯逻辑部分，零浏览器 API**）
//!
//! # 两件事，别混
//!
//! | 职责 | 归谁 |
//! |---|---|
//! | 帧头打包 / 下行解析 / 节拍调度 / 策略对象 | 本文件（host 上可单测，判据 P8） |
//! | canvas 640×360 抽帧、`toBlob`、`<video>` 挂流 | [`super::runtime`]（唯一浏览器 API 落点） |
//!
//! # 协议（v2.1 §2，上下行同形）
//!
//! ```text
//! [4B magic "ORZV" (0x4F 0x52 0x5A 0x56)][1B kind][payload...]
//! ```
//!
//! | kind | 方向 | 含义 |
//! |---|---|---|
//! | 0x01 | 下行 | 云端画面（**预留**：v1 只计数、不实现出图） |
//! | 0x02 | 上行 | 摄像头帧（JPEG 字节） |
//! | 0x03 | 上行 | 屏幕帧（JPEG 字节） |
//! | 其他 | — | 丢弃 + 计数，**不 panic** |
//!
//! 魔数是**正向判别**：不以 ORZV 开头的二进制帧一律属于音频（EBML/WebM 片），
//! 音频路径零改动（服务端 `on_binary` 同一判据）。

use super::capture::CaptureSource;

/// 帧头魔数 `"ORZV"` = 0x4F 0x52 0x5A 0x56（v2.1 §2）
pub const VISION_MAGIC: [u8; 4] = [0x4F, 0x52, 0x5A, 0x56];

/// 帧头长度：4B 魔数 + 1B kind
pub const VISION_HEADER_LEN: usize = 5;

/// 下行 kind：云端画面（预留：v1 只计数、不出图）
pub const KIND_CLOUD_FRAME: u8 = 0x01;

/// 上行帧的源（决定 kind 字节）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionKind {
    /// 摄像头帧 → 0x02
    Camera,
    /// 屏幕帧 → 0x03
    Screen,
}

impl VisionKind {
    /// 帧头里的 1 字节 kind
    pub const fn wire_byte(self) -> u8 {
        match self {
            Self::Camera => 0x02,
            Self::Screen => 0x03,
        }
    }

    /// 与采集状态机的源一一对应（摄像头 / 屏幕同一路抽帧，只 kind 不同）
    pub const fn from_source(source: CaptureSource) -> Self {
        match source {
            CaptureSource::Camera => Self::Camera,
            CaptureSource::Screen => Self::Screen,
        }
    }
}

/// 上行帧打包：`[4B "ORZV"][1B kind][payload...]`（5B 头 + 原样 payload）
pub fn build_uplink_frame(kind: VisionKind, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(VISION_HEADER_LEN + payload.len());
    frame.extend_from_slice(&VISION_MAGIC);
    frame.push(kind.wire_byte());
    frame.extend_from_slice(payload);
    frame
}

/// payload 是否在上行门禁内（复用 `common::mime::MAX_VISION_IMAGE_BYTES`，10MB）
pub fn payload_within_limit(payload: &[u8]) -> bool {
    (payload.len() as i64) <= common::mime::MAX_VISION_IMAGE_BYTES
}

/// 下行解析结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownlinkFrame<'a> {
    /// 0x01 云端画面（payload）—— v1 只计数，**不实现出图**
    Cloud(&'a [u8]),
    /// 未知 kind（含上行 kind 混进下行 / 0x80+ 未来扩展）→ 丢弃 + 计数
    UnknownKind(u8),
    /// 长度不足 5B 或前 4B 不是 ORZV → 丢弃 + 计数（非视觉帧）
    Malformed,
}

/// 解析一帧下行二进制：只认 `[ORZV][kind][payload]`。
///
/// **永不 panic**：任意长度（含 0 / 1 / 4 字节）、任意内容都落在三个分支之一。
pub fn parse_downlink(bytes: &[u8]) -> DownlinkFrame<'_> {
    if bytes.len() < VISION_HEADER_LEN || bytes[..4] != VISION_MAGIC {
        return DownlinkFrame::Malformed;
    }
    match bytes[4] {
        KIND_CLOUD_FRAME => DownlinkFrame::Cloud(&bytes[VISION_HEADER_LEN..]),
        other => DownlinkFrame::UnknownKind(other),
    }
}

/// 下行计数（观测用；v1 不出图）
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DownlinkStats {
    /// 0x01 云端画面帧（预留，只计数）
    pub cloud_frames: u32,
    /// 未知 kind 丢弃数
    pub unknown_kind: u32,
    /// 长度不足 5B / 魔数不符 丢弃数
    pub malformed: u32,
}

impl DownlinkStats {
    /// 按解析结果记一笔
    pub fn record(&mut self, parsed: DownlinkFrame<'_>) {
        match parsed {
            DownlinkFrame::Cloud(_) => self.cloud_frames += 1,
            DownlinkFrame::UnknownKind(_) => self.unknown_kind += 1,
            DownlinkFrame::Malformed => self.malformed += 1,
        }
    }
}

/// 可选变化门控（MAD）接口位：输入一帧 JPEG 字节，返回「这帧值不值得上行」。
///
/// **v1 不实现任何 MAD 算法**（v2.2 §3：变化检测从「必选门控」降为「可选优化」）。
/// 默认 `None` = 固定节拍、每拍都上行；将来要开 MAD 时在这里挂一个纯函数。
pub type ChangeGate = fn(&[u8]) -> bool;

/// 默认节拍：3s/帧（**一处可调**：改这里即全链路生效）
pub const DEFAULT_VISION_INTERVAL_MS: u32 = 3_000;

/// 调度轮询 tick（毫秒）：循环每 250ms 问一次 `FrameScheduler::poll`
/// （是否到期由纯逻辑决定，不由这个常量决定）
pub const SCHEDULER_TICK_MS: u32 = 250;

/// 视觉上行策略（**单一策略对象，一处可调**）
///
/// 全链路只认 [`DEFAULT_VISION_POLICY`] 这一个常量（v2.2 §3 修订二）：
/// 想改节拍就改 [`DEFAULT_VISION_INTERVAL_MS`]（或在构造时换 policy），
/// 不在第二处写死 3000。
#[derive(Debug, Clone, Copy)]
pub struct VisionPolicy {
    /// 抽帧节拍（毫秒）：默认 3000 = 3s/帧
    pub interval_ms: u32,
    /// 可选变化门控接口位：`None` = 不开（默认，固定节拍）
    pub change_gate: Option<ChangeGate>,
}

impl VisionPolicy {
    /// 默认策略：3s/帧、不开变化门控
    pub const fn new() -> Self {
        Self {
            interval_ms: DEFAULT_VISION_INTERVAL_MS,
            change_gate: None,
        }
    }

    /// 自定义节拍（其余同默认）
    pub const fn with_interval_ms(interval_ms: u32) -> Self {
        Self {
            interval_ms,
            change_gate: None,
        }
    }

    /// 这一帧能不能上行（门控接口位：`None` → 全通）
    pub fn gate_allows(&self, payload: &[u8]) -> bool {
        match self.change_gate {
            Some(gate) => gate(payload),
            None => true,
        }
    }
}

impl Default for VisionPolicy {
    fn default() -> Self {
        Self::new()
    }
}

/// 生产默认策略（单一策略对象）：节拍取自 [`DEFAULT_VISION_INTERVAL_MS`]，
/// 改那一个常量即全链路生效（不在第二处写死 3000）。
pub const DEFAULT_VISION_POLICY: VisionPolicy =
    VisionPolicy::with_interval_ms(DEFAULT_VISION_INTERVAL_MS);

/// 抽帧调度器（纯逻辑）：决定「这一拍该不该抽」。
///
/// - `start(now)` 后第一拍**立刻到期**（进流即出首帧），之后每 `interval_ms` 一拍；
/// - `stop()` **幂等**：重复停不 panic、不重复清状态；停止后 `poll` 恒 `false`。
#[derive(Debug, Clone, Copy)]
pub struct FrameScheduler {
    policy: VisionPolicy,
    running: bool,
    next_due_ms: u64,
    /// 会话代号：每次「停 → 启」自增，抽帧循环拿它认「我还是不是当前那一轮」
    generation: u64,
}

impl FrameScheduler {
    /// 以策略构造（未启动）
    pub const fn new(policy: VisionPolicy) -> Self {
        Self {
            policy,
            running: false,
            next_due_ms: 0,
            generation: 0,
        }
    }

    /// 启动节拍：`now_ms` 立刻到期，之后每 `interval_ms` 一拍。
    /// 返回是否由停转启（已运行后再 start 是 no-op，返回 false，不重置节拍）。
    pub fn start(&mut self, now_ms: u64) -> bool {
        if self.running {
            return false;
        }
        self.running = true;
        self.generation = self.generation.wrapping_add(1);
        self.next_due_ms = now_ms;
        true
    }

    /// 会话代号：抽帧循环在启动时取一次，每拍校验。
    /// 换代后旧循环的代号对不上 → 自行退出（不会与新循环重复抽帧）。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 停止节拍（幂等）。返回是否真的从运行转为停止。
    pub fn stop(&mut self) -> bool {
        let was_running = self.running;
        self.running = false;
        was_running
    }

    /// 是否在运行
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// 当前策略
    pub fn policy(&self) -> VisionPolicy {
        self.policy
    }

    /// 节拍（毫秒）
    pub fn interval_ms(&self) -> u32 {
        self.policy.interval_ms
    }

    /// 到点了没：运行中且 `now_ms >= 下一拍到期` → 返回 true 并推进下一拍。
    /// 未运行恒 `false`（停止后不再抽帧）。
    pub fn poll(&mut self, now_ms: u64) -> bool {
        if !self.running || now_ms < self.next_due_ms {
            return false;
        }
        // interval 0 会让下一拍恒到期（每 tick 一帧）→ 至少 1ms，防呆
        let interval = self.policy.interval_ms.max(1) as u64;
        self.next_due_ms = now_ms.saturating_add(interval);
        true
    }
}

/// 抽帧调度的一拍（纯逻辑）：**到期且当前有活跃源** → 返回该抽哪一路的帧，否则 `None`。
/// （到点了但没在采时，节拍照样推进 —— 不把「没采」攒成事后补拍。）
///
/// 停止后（`stop()`）恒 `None` —— 「停止后不再抽帧」的可测形态。
/// 活跃源用 `Option<CaptureSource>`（`None` = Idle / 请求中，没在采）。
pub fn poll_due_frame(
    scheduler: &mut FrameScheduler,
    now_ms: u64,
    active: Option<CaptureSource>,
) -> Option<VisionKind> {
    // 先轮到点：节拍照走（有源没源都推进下一拍），再决定这一拍有没有源可抽
    if !scheduler.poll(now_ms) {
        return None;
    }
    active.map(VisionKind::from_source)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── 帧头字节布局（验收 1）──

    /// 断什么：帧头魔数写错 / 只有 4B 没有 kind / 摄像头帧 kind 不是 0x02。
    #[test]
    fn v21_uplink_frame_header_layout_camera() {
        let payload = [0xAA, 0xBB, 0xCC];
        let frame = build_uplink_frame(VisionKind::Camera, &payload);
        assert_eq!(frame.len(), VISION_HEADER_LEN + payload.len());
        assert_eq!(&frame[..4], &[0x4F, 0x52, 0x5A, 0x56], "魔数必须是 ORZV");
        assert_eq!(frame[4], 0x02, "摄像头 kind = 0x02");
        assert_eq!(&frame[5..], &payload, "payload 必须原样跟在 5B 头后");
    }

    /// 断什么：屏幕帧 kind 不是 0x03；空 payload 时帧头长度不对。
    #[test]
    fn v21_uplink_frame_header_layout_screen() {
        let frame = build_uplink_frame(VisionKind::Screen, &[0x01]);
        assert_eq!(&frame[..5], &[0x4F, 0x52, 0x5A, 0x56, 0x03]);
        assert_eq!(frame.len(), 6);

        let empty = build_uplink_frame(VisionKind::Screen, &[]);
        assert_eq!(empty, vec![0x4F, 0x52, 0x5A, 0x56, 0x03]);
    }

    /// 断什么：kind 字节与采集源对应错（摄像头/屏幕装反）。
    #[test]
    fn v21_vision_kind_maps_from_capture_source() {
        assert_eq!(
            VisionKind::from_source(CaptureSource::Camera),
            VisionKind::Camera
        );
        assert_eq!(
            VisionKind::from_source(CaptureSource::Screen),
            VisionKind::Screen
        );
        assert_eq!(VisionKind::Camera.wire_byte(), 0x02);
        assert_eq!(VisionKind::Screen.wire_byte(), 0x03);
    }

    // ── 下行解析（验收 1）──

    /// 断什么：0x01 云端画面帧被当未知 kind 丢掉，或 payload 切错。
    #[test]
    fn v21_downlink_cloud_frame_is_parsed() {
        let bytes = [0x4F, 0x52, 0x5A, 0x56, 0x01, 9, 8, 7];
        assert_eq!(parse_downlink(&bytes), DownlinkFrame::Cloud(&[9, 8, 7]));
    }

    /// 断什么：未知 kind（含上行 kind 混进下行 0x02 / 0x03、未来扩展 0x80）没被计数。
    #[test]
    fn v21_downlink_unknown_kind_is_dropped_with_count() {
        for kind in [0x00u8, 0x02, 0x03, 0x7F, 0x80, 0xFF] {
            let bytes = [0x4F, 0x52, 0x5A, 0x56, kind, 1, 2];
            assert_eq!(
                parse_downlink(&bytes),
                DownlinkFrame::UnknownKind(kind),
                "kind 0x{kind:02X} 应判未知"
            );
        }
    }

    /// 断什么：长度不足 5B / 魔数不符时 panic（切片越界）或被当成有效帧。
    #[test]
    fn v21_downlink_short_or_bad_magic_is_dropped_not_panic() {
        // 长度 0/1/2/3/4 都不许 panic
        let cases: &[&[u8]] = &[
            &[],
            &[0x4F],
            &[0x4F, 0x52],
            &[0x4F, 0x52, 0x5A],
            &[0x4F, 0x52, 0x5A, 0x56],
            &[0x00, 0x52, 0x5A, 0x56, 0x01], // 魔数第 1 字节错
            &[0x4F, 0x00, 0x5A, 0x56, 0x01], // 魔数第 2 字节错
            &[0x4F, 0x52, 0x00, 0x56, 0x01],
            &[0x4F, 0x52, 0x5A, 0x00, 0x01],
            &[0x1A, 0x45, 0xDF, 0xA3, 0x01], // EBML 音频片头：不是 ORZV
        ];
        for bytes in cases {
            assert_eq!(
                parse_downlink(bytes),
                DownlinkFrame::Malformed,
                "应判 Malformed：{bytes:?}"
            );
        }
    }

    /// 断什么：统计计数把三类混在一起（未知 kind 算进云端画面）。
    #[test]
    fn v21_downlink_stats_counts_each_class() {
        let mut stats = DownlinkStats::default();
        stats.record(parse_downlink(&[0x4F, 0x52, 0x5A, 0x56, 0x01]));
        stats.record(parse_downlink(&[0x4F, 0x52, 0x5A, 0x56, 0x01, 1]));
        stats.record(parse_downlink(&[0x4F, 0x52, 0x5A, 0x56, 0x77]));
        stats.record(parse_downlink(&[0x4F, 0x52]));
        assert_eq!(stats.cloud_frames, 2);
        assert_eq!(stats.unknown_kind, 1);
        assert_eq!(stats.malformed, 1);
    }

    // ── 节拍：默认 3s 且一处可调（验收 1）──

    /// 断什么：默认节拍不是 3s（有人改成 1s / 5s 没走策略对象）。
    #[test]
    fn v22_default_policy_is_3s_per_frame() {
        assert_eq!(DEFAULT_VISION_INTERVAL_MS, 3_000);
        assert_eq!(DEFAULT_VISION_POLICY.interval_ms, 3_000);
        assert!(
            DEFAULT_VISION_POLICY.change_gate.is_none(),
            "默认不开变化门控（v2.2：可选优化）"
        );
        assert_eq!(
            FrameScheduler::new(DEFAULT_VISION_POLICY).interval_ms(),
            3_000
        );
    }

    /// 断什么：首拍要等一个整周期（进流 3s 没画面）；之后节拍不对（漂成 2s 或每 tick 都拍）。
    #[test]
    fn v22_scheduler_first_frame_immediately_then_every_3s() {
        let mut s = FrameScheduler::new(DEFAULT_VISION_POLICY);
        assert!(s.start(1_000), "首次 start 应生效");
        assert!(s.poll(1_000), "首拍立刻到期");
        assert!(!s.poll(1_250), "250ms 后不该再拍");
        assert!(!s.poll(3_999), "3.999s 不该拍");
        assert!(s.poll(4_000), "整 3s 后应再拍");
        assert!(!s.poll(6_999));
        assert!(s.poll(7_000));
    }

    /// 断什么：节拍写死在别处（换 policy 不生效 → 不是「一处可调」）。
    #[test]
    fn v22_scheduler_interval_is_configurable_via_policy() {
        let five_s = FrameScheduler::new(VisionPolicy::with_interval_ms(5_000));
        let mut s = five_s;
        s.start(0);
        assert!(s.poll(0));
        assert!(!s.poll(4_999), "5s 档不到 5s 不该拍");
        assert!(s.poll(5_000));
        assert_eq!(s.interval_ms(), 5_000);
    }

    /// 断什么：stop 之后再 poll 还产帧（挂断后仍在抽帧/上行）。
    #[test]
    fn v22_scheduler_stop_halts_frames_idempotently() {
        let mut s = FrameScheduler::new(DEFAULT_VISION_POLICY);
        s.start(0);
        assert!(s.poll(0));
        assert!(s.stop(), "运行中 stop 返回 true");
        assert!(!s.stop(), "重复 stop 幂等（返回 false，不 panic）");
        assert!(!s.poll(3_000), "停止后不再到期");
        assert!(!s.poll(60_000));
    }

    /// 断什么：未 start 的调度器会产帧；或 start 两次重置了节拍。
    #[test]
    fn v22_scheduler_poll_before_start_and_double_start() {
        let mut s = FrameScheduler::new(DEFAULT_VISION_POLICY);
        assert!(!s.poll(0), "未启动不该拍");
        assert!(s.start(100));
        assert!(s.poll(100));
        // 运行中再 start：no-op（不把下一拍重置到 now）
        assert!(!s.start(200));
        assert!(!s.poll(3_099), "下一拍仍按 100+3000=3100，差 1ms 不该拍");
        assert!(s.poll(3_100), "到点应拍（若被 start(200) 重置会晚到 3200）");
    }

    /// 断什么：变化门控接口位默认被打开（把必选门控的旧口径带回来），
    /// 或挂上自定义门控后不被调用。
    #[test]
    fn v22_change_gate_slot_defaults_off_and_can_be_plugged() {
        let policy = DEFAULT_VISION_POLICY;
        assert!(policy.change_gate.is_none());
        assert!(policy.gate_allows(b"any"), "未开门控 → 全通");

        fn reject_all(_: &[u8]) -> bool {
            false
        }
        let gated = VisionPolicy {
            interval_ms: 3_000,
            change_gate: Some(reject_all),
        };
        assert!(!gated.gate_allows(b"any"), "挂上的门控必须被调用");
    }

    /// 断什么：payload 超限判定把边界算错（恰好 10MB 被拒 / 10MB+1 被放行）。
    #[test]
    fn v21_payload_limit_uses_common_constant() {
        let max = common::mime::MAX_VISION_IMAGE_BYTES as usize;
        assert!(payload_within_limit(&vec![0u8; max]), "恰好上限应放行");
        assert!(!payload_within_limit(&vec![0u8; max + 1]), "超 1 字节应拒");
        assert!(payload_within_limit(&[]));
    }

    /// 断什么：停止后仍按到期吐帧（挂断 / 点关闭后还在抽帧）。
    #[test]
    fn v22_poll_due_frame_returns_none_after_stop() {
        let mut s = FrameScheduler::new(DEFAULT_VISION_POLICY);
        s.start(0);
        assert_eq!(
            poll_due_frame(&mut s, 0, Some(CaptureSource::Camera)),
            Some(VisionKind::Camera),
            "到期 + 有活跃源 → 该抽摄像头帧"
        );
        assert_eq!(
            poll_due_frame(&mut s, 3_000, Some(CaptureSource::Screen)),
            Some(VisionKind::Screen),
            "屏幕源同一路，kind 跟着源走"
        );
        s.stop();
        assert_eq!(
            poll_due_frame(&mut s, 6_000, Some(CaptureSource::Screen)),
            None
        );
        // 有源但没到期 → 不抽
        let mut s2 = FrameScheduler::new(DEFAULT_VISION_POLICY);
        s2.start(0);
        assert_eq!(poll_due_frame(&mut s2, 0, None), None, "没活跃源不抽");
        assert_eq!(
            poll_due_frame(&mut s2, 10, Some(CaptureSource::Camera)),
            None
        );
    }

    /// 断什么：换代后旧循环还能继续抽帧（stop 后立刻再 start，旧循环凭旧代号
    /// 与新循环同时到期 → 双倍抽帧 / 双倍上行）。
    #[test]
    fn v22_generation_advances_on_restart_so_stale_pump_exits() {
        let mut s = FrameScheduler::new(DEFAULT_VISION_POLICY);
        s.start(0);
        let gen1 = s.generation();
        s.stop();
        s.start(100);
        let gen2 = s.generation();
        assert_ne!(gen1, gen2, "重新 start 必须换代（旧循环凭旧代号退出）");
        // 未 stop 的重复 start 不换代
        assert!(!s.start(200));
        assert_eq!(s.generation(), gen2, "运行中重复 start 是 no-op，不换代");
    }
}
