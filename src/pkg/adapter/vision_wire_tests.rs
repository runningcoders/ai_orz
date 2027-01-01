//! `vision_wire` 单测：上行分流判据 + 下行帧头约定
//!
//! 帧头同形：`[4B "ORZV"][1B kind][payload]`。

use super::vision_wire::*;

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(VISION_FRAME_HEADER_BYTES + payload.len());
    bytes.extend_from_slice(&VISION_FRAME_MAGIC);
    bytes.push(kind);
    bytes.extend_from_slice(payload);
    bytes
}

#[test]
fn short_or_foreign_bytes_go_to_audio() {
    // 长度不足 5（含空切片）
    assert_eq!(classify_uplink(&[]), VisionWireDecision::Audio);
    assert_eq!(classify_uplink(b"ORZ"), VisionWireDecision::Audio);
    assert_eq!(classify_uplink(b"ORZV"), VisionWireDecision::Audio);
    // 长度够但前 4B 不是魔数（EBML 音频片以 0x1A 0x45 0xDF 0xA3 开头）
    assert_eq!(
        classify_uplink(&[0x1A, 0x45, 0xDF, 0xA3, 0x02, 0x00]),
        VisionWireDecision::Audio
    );
    let mut near = *b"ORZW";
    near[3] = b'W';
    assert_eq!(classify_uplink(&near), VisionWireDecision::Audio);
}

#[test]
fn uplink_camera_and_screen_are_recognized() {
    let cam = frame(KIND_UPLINK_CAMERA, &[0xAA, 0xBB]);
    match classify_uplink(&cam) {
        VisionWireDecision::Uplink { kind, payload } => {
            assert_eq!(kind, KIND_UPLINK_CAMERA);
            assert_eq!(payload, &[0xAA, 0xBB]);
        }
        other => panic!("expected Uplink, got {other:?}"),
    }

    let screen = frame(KIND_UPLINK_SCREEN, &[0x01]);
    match classify_uplink(&screen) {
        VisionWireDecision::Uplink { kind, payload } => {
            assert_eq!(kind, KIND_UPLINK_SCREEN);
            assert_eq!(payload, &[0x01]);
        }
        other => panic!("expected Uplink, got {other:?}"),
    }
}

#[test]
fn empty_payload_is_dropped_not_uplink() {
    assert_eq!(
        classify_uplink(&frame(KIND_UPLINK_CAMERA, &[])),
        VisionWireDecision::EmptyPayload {
            kind: KIND_UPLINK_CAMERA
        }
    );
    assert_eq!(
        classify_uplink(&frame(KIND_UPLINK_SCREEN, &[])),
        VisionWireDecision::EmptyPayload {
            kind: KIND_UPLINK_SCREEN
        }
    );
}

#[test]
fn unknown_kinds_are_dropped_without_panic() {
    for kind in [
        KIND_DOWNLINK_CLOUD_VISION,
        0x00,
        0x04,
        KIND_RESERVED_FROM,
        0x81,
        0xFF,
    ] {
        let bytes = frame(kind, &[0x11, 0x22]);
        assert_eq!(
            classify_uplink(&bytes),
            VisionWireDecision::UnknownKind { kind },
            "kind {kind:#04x} 必须判为未知"
        );
    }
}

#[test]
fn header_parse_boundaries() {
    assert!(VisionFrameHeader::parse(b"ORZV").is_none());
    assert!(VisionFrameHeader::parse(b"ORZ").is_none());

    let empty = frame(KIND_UPLINK_SCREEN, &[]);
    let parsed = VisionFrameHeader::parse(&empty).expect("len == 5 也是合法帧头");
    assert_eq!(parsed.kind, KIND_UPLINK_SCREEN);
    assert!(parsed.payload.is_empty());

    let with_payload = frame(KIND_UPLINK_CAMERA, &[9, 8, 7]);
    let parsed = VisionFrameHeader::parse(&with_payload).unwrap();
    assert_eq!(parsed.kind, KIND_UPLINK_CAMERA);
    assert_eq!(parsed.payload, &[9, 8, 7]);
}

#[test]
fn kind_predicates() {
    assert!(is_known_downlink_kind(KIND_DOWNLINK_CLOUD_VISION));
    assert!(!is_known_downlink_kind(KIND_UPLINK_CAMERA));
    assert!(!is_known_downlink_kind(KIND_UPLINK_SCREEN));
    assert!(!is_known_downlink_kind(KIND_RESERVED_FROM));

    assert!(!is_reserved_extension_kind(KIND_DOWNLINK_CLOUD_VISION));
    assert!(!is_reserved_extension_kind(0x7F));
    assert!(is_reserved_extension_kind(KIND_RESERVED_FROM));
    assert!(is_reserved_extension_kind(0xFF));
}

#[test]
fn downlink_frame_split() {
    // 空切片 / 短帧 / 非魔数 → 不是视觉帧
    assert_eq!(split_downlink_frame(&[]), DownlinkFrame::NotVisionFrame);
    assert_eq!(split_downlink_frame(b"ORZV"), DownlinkFrame::NotVisionFrame);
    assert_eq!(
        split_downlink_frame(&[0x1A, 0x45, 0xDF, 0xA3, 0x01, 0x00]),
        DownlinkFrame::NotVisionFrame
    );

    // 0x01 带 payload → 云端画面（预留）
    let cloud = frame(KIND_DOWNLINK_CLOUD_VISION, &[1, 2, 3]);
    match split_downlink_frame(&cloud) {
        DownlinkFrame::CloudVision { payload } => assert_eq!(payload, &[1, 2, 3]),
        other => panic!("expected CloudVision, got {other:?}"),
    }

    // 0x01 空 payload → Unknown（不算有效帧）
    assert_eq!(
        split_downlink_frame(&frame(KIND_DOWNLINK_CLOUD_VISION, &[])),
        DownlinkFrame::Unknown {
            kind: KIND_DOWNLINK_CLOUD_VISION,
            payload_len: 0
        }
    );

    // 上行 kind 出现在下行通道 → Unknown
    assert_eq!(
        split_downlink_frame(&frame(KIND_UPLINK_CAMERA, &[7])),
        DownlinkFrame::Unknown {
            kind: KIND_UPLINK_CAMERA,
            payload_len: 1
        }
    );
    assert_eq!(
        split_downlink_frame(&frame(0x80, &[7, 8])),
        DownlinkFrame::Unknown {
            kind: 0x80,
            payload_len: 2
        }
    );
}

#[test]
fn downlink_stats_count_only_unknown() {
    let stats = DownlinkFrameStats::default();
    let cloud = frame(KIND_DOWNLINK_CLOUD_VISION, &[1]);
    let unknown = frame(0x90, &[2]);

    assert!(stats.observe(&DownlinkFrame::CloudVision { payload: &[1] }));
    assert!(!stats.observe(&DownlinkFrame::Unknown {
        kind: 0x90,
        payload_len: 1
    }));
    assert!(!stats.observe(&DownlinkFrame::NotVisionFrame));
    assert_eq!(stats.unknown_kind(), 1);

    // 走真实 split 路径再累加一次
    assert!(!stats.observe(&split_downlink_frame(&unknown)));
    assert!(stats.observe(&split_downlink_frame(&cloud)));
    assert_eq!(stats.unknown_kind(), 2);
}
