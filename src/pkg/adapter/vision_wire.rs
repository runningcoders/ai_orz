//! 视觉帧线协议：上下行同形帧头
//!
//! ```text
//! [4B magic "ORZV" (0x4F 0x52 0x5A 0x56)][1B kind][payload]
//! ```
//!
//! 为什么加 4 字节魔数：通话 WS 的 binary 通道上行的全是 EBML 音频片
//! （`voice/segmenter.rs` 靠魔数 `1A 45 DF A3` 切段），首字节不能被 kind 占用。
//! 因此视觉帧用**正向魔数判别**：帧长 ≥ 5 且前 4B == `ORZV` 才算视觉帧，
//! 否则一律按音频片走原通路（音频路径与背压语义一行不改）。
//!
//! kind 空间：
//! - `0x01` 下行 云端画面（**预留**：v1 不实现云端出图，只落协议约定）
//! - `0x02` 上行 摄像头帧（JPEG）
//! - `0x03` 上行 屏幕帧（JPEG）
//! - `0x80+` 后续扩展
//!
//! 这里**只做协议级判别**（魔数 / 长度 / kind），不做内容判定：mime 白名单与
//! 张数上限是**消费层**「喂大模型吃图」的判据（`awakening::image_part_admission`）。
//! 今天消费层是 Think 直注的兼容实现，将来接入眼器官（`Lane::Vision`）时摄取层一行不改。
//! 不下沉预设立场：不做 VP8/H264 的理由是「今天兼容接口是静态图 + 服务端无解码能力」，
//! 不是永久封印（kind 0x80+ 留扩展口）。

use std::sync::atomic::{AtomicUsize, Ordering};

/// 视觉帧魔数 b"ORZV"（0x4F 0x52 0x5A 0x56）
pub const VISION_FRAME_MAGIC: [u8; 4] = *b"ORZV";

/// 帧头长度：4B 魔数 + 1B kind
pub const VISION_FRAME_HEADER_BYTES: usize = 5;

/// 下行：云端画面（预留，v1 不实现云端出图）
pub const KIND_DOWNLINK_CLOUD_VISION: u8 = 0x01;

/// 上行：摄像头帧
pub const KIND_UPLINK_CAMERA: u8 = 0x02;

/// 上行：屏幕帧
pub const KIND_UPLINK_SCREEN: u8 = 0x03;

/// 从此值起为后续扩展保留（0x80+）
pub const KIND_RESERVED_FROM: u8 = 0x80;

/// 是否落在 0x80+ 扩展保留区
pub fn is_reserved_extension_kind(kind: u8) -> bool {
    kind >= KIND_RESERVED_FROM
}

/// 解析出的视觉帧头 + payload 视图
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisionFrameHeader<'a> {
    pub kind: u8,
    pub payload: &'a [u8],
}

impl<'a> VisionFrameHeader<'a> {
    /// 帧长 ≥ 5 且前 4B == `ORZV` 才算视觉帧（否则 `None` = 不是视觉帧）
    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < VISION_FRAME_HEADER_BYTES || bytes[..4] != VISION_FRAME_MAGIC {
            return None;
        }
        Some(Self {
            kind: bytes[4],
            payload: &bytes[VISION_FRAME_HEADER_BYTES..],
        })
    }
}

/// 上行二进制帧（`call_session::on_binary`）的判别结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionWireDecision<'a> {
    /// 不是视觉帧（长度 < 5 或前 4B 不是 `ORZV`）→ 原样走音频通路
    Audio,
    /// 上行视觉帧：kind ∈ {0x02, 0x03}，payload 非空
    Uplink { kind: u8, payload: &'a [u8] },
    /// 视觉帧头但 payload 为空 → 丢弃 + 计数
    EmptyPayload { kind: u8 },
    /// 视觉帧头但 kind 不在上行集合（含下行 0x01 / 0x80+ 扩展 / 其他）→ 丢弃 + 计数
    UnknownKind { kind: u8 },
}

/// 判别一帧上行二进制：视觉帧还是音频片
///
/// 判据（协议级校验，v2.2 §2）：帧长 ≥ 5 且前 4B == `ORZV` → 视觉帧；否则 → 音频。
pub fn classify_uplink(bytes: &[u8]) -> VisionWireDecision<'_> {
    let Some(header) = VisionFrameHeader::parse(bytes) else {
        return VisionWireDecision::Audio;
    };
    match header.kind {
        KIND_UPLINK_CAMERA | KIND_UPLINK_SCREEN => {
            if header.payload.is_empty() {
                VisionWireDecision::EmptyPayload { kind: header.kind }
            } else {
                VisionWireDecision::Uplink {
                    kind: header.kind,
                    payload: header.payload,
                }
            }
        }
        _ => VisionWireDecision::UnknownKind { kind: header.kind },
    }
}

/// 下行 kind 是否已知（v1 仅 `0x01` 云端画面，且只做协议约定）
pub fn is_known_downlink_kind(kind: u8) -> bool {
    kind == KIND_DOWNLINK_CLOUD_VISION
}

/// 下行帧（服务端 → 前端）解析视图
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownlinkFrame<'a> {
    /// 云端画面（0x01，**预留**：v1 只落协议约定，不实现云端出图）
    CloudVision { payload: &'a [u8] },
    /// 未知 kind 或空 payload → 丢弃 + 计数，不 panic
    Unknown { kind: u8, payload_len: usize },
    /// 不是视觉帧（长度 < 5 或前 4B 不是 `ORZV`；空切片同样落这里）
    NotVisionFrame,
}

/// 下行帧解析：空切片 / 短帧安全（不 panic）
pub fn split_downlink_frame(bytes: &[u8]) -> DownlinkFrame<'_> {
    let Some(header) = VisionFrameHeader::parse(bytes) else {
        return DownlinkFrame::NotVisionFrame;
    };
    if is_known_downlink_kind(header.kind) && !header.payload.is_empty() {
        return DownlinkFrame::CloudVision {
            payload: header.payload,
        };
    }
    DownlinkFrame::Unknown {
        kind: header.kind,
        payload_len: header.payload.len(),
    }
}

/// 下行帧观察计数（未知 kind 丢弃计数，不 panic）
#[derive(Debug, Default)]
pub struct DownlinkFrameStats {
    unknown_kind: AtomicUsize,
}

impl DownlinkFrameStats {
    /// 观察一帧：返回该帧是否可被 v1 消费（已知 kind 且 payload 非空）；
    /// 不可消费的记入 `unknown_kind` 计数后丢弃。
    pub fn observe(&self, frame: &DownlinkFrame<'_>) -> bool {
        match frame {
            DownlinkFrame::CloudVision { .. } => true,
            DownlinkFrame::Unknown { .. } => {
                self.unknown_kind.fetch_add(1, Ordering::SeqCst);
                false
            }
            DownlinkFrame::NotVisionFrame => false,
        }
    }

    pub fn unknown_kind(&self) -> usize {
        self.unknown_kind.load(Ordering::SeqCst)
    }
}
