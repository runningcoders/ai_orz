//! 视觉帧槽：每通话会话 × 每源（摄像头 / 屏幕）一槽，latest-wins
//!
//! 视觉帧是**状态流**不是事件流：旧帧一旦过去就没有价值，因此最新帧直接覆盖旧帧，
//! 不排队、不背压（与音频片「丢一片少一个字」的事件流语义相反）。
//! 帧槽挂在 `VoiceEarSlot` 上（每通话会话一份），写入走同步方法 —— **视频路径绝不 await**，
//! 否则一帧积压会反压 WS 读循环、阻塞音频。
//!
//! 摄取层只做**协议级校验**（魔数 / 长度 / kind / 槽内存上限，见
//! `pkg::adapter::vision_wire` 与 `call_session::on_binary`）；mime 白名单、张数上限
//! 这类**内容判定属于消费层**（今天＝Think 直注的兼容实现，走
//! `awakening::image_part_admission`；将来眼器官接入时判据不同，摄取层一行不改）。

use crate::models::cortex_types::ImagePart;
use crate::pkg::adapter::vision_wire::{KIND_UPLINK_CAMERA, KIND_UPLINK_SCREEN};
use crate::service::domain::runtime::awakening::image_part_admission;
use base64::Engine as _;
use std::collections::HashMap;
use std::sync::Mutex;

/// 给消费层的 MIME 提示（今天由 kind 派生：两个上行 kind 都是 JPEG 单帧）。
/// **提示不是筛选条件** —— 准入仍由消费层判定。
pub const VISION_FRAME_MIME_HINT: &str = "image/jpeg";

/// 视觉帧来源（每源一槽，latest-wins）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VisionFrameSource {
    Camera,
    Screen,
}

impl VisionFrameSource {
    /// 由上行帧 kind 派生来源（0x02 摄像头 / 0x03 屏幕）
    pub fn from_uplink_kind(kind: u8) -> Option<Self> {
        match kind {
            KIND_UPLINK_CAMERA => Some(Self::Camera),
            KIND_UPLINK_SCREEN => Some(Self::Screen),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Screen => "screen",
        }
    }
}

/// 一帧视觉信号（帧槽里的一条）
#[derive(Debug, Clone)]
pub struct VisionFrame {
    /// 来源（摄像头 / 屏幕）
    pub source: VisionFrameSource,
    /// 给消费层的 MIME 提示（**不是筛选条件**）
    pub mime_hint: &'static str,
    /// 原始压缩帧字节（边缘侧已降采样压缩；服务端不落盘、不解码）
    pub bytes: Vec<u8>,
    /// 接收时刻（毫秒时间戳，服务端时钟）
    pub captured_at: i64,
}

impl VisionFrame {
    pub fn new(source: VisionFrameSource, bytes: Vec<u8>, captured_at: i64) -> Self {
        Self {
            source,
            mime_hint: VISION_FRAME_MIME_HINT,
            bytes,
            captured_at,
        }
    }

    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }
}

/// 每通话会话的视觉帧槽集合（每源一槽）
#[derive(Debug, Default)]
pub struct VisionFrameSlots {
    inner: Mutex<HashMap<VisionFrameSource, VisionFrame>>,
}

impl VisionFrameSlots {
    pub fn new() -> Self {
        Self::default()
    }

    /// 写入一帧：latest-wins —— 同源直接覆盖旧帧，不排队。
    /// 返回被顶替旧帧的字节数（原本无帧 → `None`）。
    pub fn put(
        &self,
        source: VisionFrameSource,
        bytes: Vec<u8>,
        captured_at: i64,
    ) -> Option<usize> {
        let frame = VisionFrame::new(source, bytes, captured_at);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(source, frame).map(|old| old.byte_len())
    }

    /// 装配开始前的一次性快照（clone）：本轮不因中途新帧而变
    pub fn snapshot(&self) -> Vec<VisionFrame> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // 固定顺序（摄像头 → 屏幕），保证注入顺序稳定可测
        [VisionFrameSource::Camera, VisionFrameSource::Screen]
            .into_iter()
            .filter_map(|source| guard.get(&source).cloned())
            .collect()
    }

    /// 清槽（挂断 / WS 关闭 / 通话收尾）
    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// 快照 → `ImagePart`：**复用** `awakening::image_part_admission` 做准入
/// （mime 白名单 / 10MB / 单条 4 张），**不写第二套校验**。
///
/// 准入不通过的帧跳过（不注入图像）；返回实际可注入的 part 集合。
pub fn frames_to_image_parts(frames: &[VisionFrame], already_images: usize) -> Vec<ImagePart> {
    let mut parts: Vec<ImagePart> = Vec::new();
    for frame in frames {
        let size = i64::try_from(frame.bytes.len()).unwrap_or(i64::MAX);
        let Ok(mime) = image_part_admission(frame.mime_hint, size, already_images + parts.len())
        else {
            continue;
        };
        parts.push(ImagePart {
            mime_type: mime.to_string(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(&frame.bytes),
        });
    }
    parts
}

/// 视觉帧的文本资源行：只记 **张数 + 来源 + 字节数**，
/// **base64 不进任何文本 / trace**。
pub fn describe_frames(frames: &[VisionFrame]) -> String {
    if frames.is_empty() {
        return String::new();
    }
    let sources = frames
        .iter()
        .map(|f| f.source.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let bytes = frames
        .iter()
        .map(|f| f.byte_len().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "视觉帧：{} 张（来源：{}；字节：{}）",
        frames.len(),
        sources,
        bytes
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::domain::runtime::awakening::MAX_IMAGES_PER_MESSAGE;

    #[test]
    fn latest_wins_overwrites_same_source() {
        let slots = VisionFrameSlots::new();
        assert!(slots.is_empty());

        assert_eq!(
            slots.put(VisionFrameSource::Camera, vec![1, 2, 3], 10),
            None
        );
        // 同源再写：覆盖旧帧，返回被顶替旧帧字节数（不是排队）
        assert_eq!(
            slots.put(VisionFrameSource::Camera, vec![9; 7], 20),
            Some(3)
        );
        assert_eq!(slots.len(), 1);

        let snap = slots.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].source, VisionFrameSource::Camera);
        assert_eq!(snap[0].bytes, vec![9; 7]);
        assert_eq!(snap[0].captured_at, 20);
        assert_eq!(snap[0].mime_hint, "image/jpeg");
    }

    #[test]
    fn snapshot_is_ordered_and_independent_clone() {
        let slots = VisionFrameSlots::new();
        slots.put(VisionFrameSource::Screen, vec![2; 4], 1);
        slots.put(VisionFrameSource::Camera, vec![1; 4], 2);

        let snap = slots.snapshot();
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].source, VisionFrameSource::Camera);
        assert_eq!(snap[1].source, VisionFrameSource::Screen);

        // 快照之后新帧进来：已取的快照不随之变化
        slots.put(VisionFrameSource::Screen, vec![3; 9], 3);
        assert_eq!(snap[1].bytes, vec![2; 4]);
        assert_eq!(slots.snapshot()[1].bytes, vec![3; 9]);
    }

    #[test]
    fn clear_empties_all_slots() {
        let slots = VisionFrameSlots::new();
        slots.put(VisionFrameSource::Camera, vec![1], 1);
        slots.put(VisionFrameSource::Screen, vec![2], 2);
        assert_eq!(slots.len(), 2);

        slots.clear();
        assert!(slots.is_empty());
        assert!(slots.snapshot().is_empty());
    }

    #[test]
    fn frame_source_maps_uplink_kind() {
        assert_eq!(
            VisionFrameSource::from_uplink_kind(KIND_UPLINK_CAMERA),
            Some(VisionFrameSource::Camera)
        );
        assert_eq!(
            VisionFrameSource::from_uplink_kind(KIND_UPLINK_SCREEN),
            Some(VisionFrameSource::Screen)
        );
        assert_eq!(VisionFrameSource::from_uplink_kind(0x01), None);
        assert_eq!(VisionFrameSource::from_uplink_kind(0x7f), None);
        assert_eq!(VisionFrameSource::from_uplink_kind(0x80), None);
    }

    #[test]
    fn image_parts_use_shared_admission_whitelist() {
        let ok = VisionFrame::new(VisionFrameSource::Camera, vec![0xAB; 3], 1);
        let parts = frames_to_image_parts(std::slice::from_ref(&ok), 0);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].mime_type, "image/jpeg");
        assert_eq!(
            parts[0].data_base64,
            base64::engine::general_purpose::STANDARD.encode([0xABu8; 3])
        );

        // mime 不在视觉白名单 → 准入拒绝（复用同一 admission，不是第二套校验）
        let mut bad = VisionFrame::new(VisionFrameSource::Camera, vec![0xAB; 3], 1);
        bad.mime_hint = "image/bmp";
        assert!(frames_to_image_parts(&[bad], 0).is_empty());
    }

    #[test]
    fn image_parts_respect_count_budget() {
        let frames = vec![
            VisionFrame::new(VisionFrameSource::Camera, vec![1], 1),
            VisionFrame::new(VisionFrameSource::Screen, vec![2], 2),
        ];
        assert_eq!(frames_to_image_parts(&frames, 0).len(), 2);
        // 已达 4 张上限 → 一张都不注
        assert!(frames_to_image_parts(&frames, MAX_IMAGES_PER_MESSAGE).is_empty());
        // 只剩 1 张额度 → 只注第 1 张
        assert_eq!(
            frames_to_image_parts(&frames, MAX_IMAGES_PER_MESSAGE - 1).len(),
            1
        );
    }

    #[test]
    fn describe_frames_has_no_base64() {
        let frames = vec![
            VisionFrame::new(VisionFrameSource::Camera, vec![0xDE, 0xAD, 0xBE, 0xEF], 1),
            VisionFrame::new(VisionFrameSource::Screen, vec![0x01; 10], 2),
        ];
        let line = describe_frames(&frames);
        assert!(line.contains("2 张"), "{line}");
        assert!(line.contains("camera"), "{line}");
        assert!(line.contains("screen"), "{line}");
        assert!(line.contains('4') && line.contains("10"), "{line}");
        // 张数 + 来源 + 字节数之外不得带出图像数据
        assert_eq!(line, "视觉帧：2 张（来源：camera, screen；字节：4, 10）");
        assert!(!line.contains("3q2"), "{line}");
        assert!(describe_frames(&[]).is_empty());
    }
}
