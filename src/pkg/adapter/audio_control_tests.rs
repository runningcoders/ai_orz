//! 语音**入站**控制帧编解码单测（W8 ① 的类型定义层断言 + 解码分支全覆盖）
//!
//! # 为什么全部是 `#[test]`，一个 `#[tokio::test]` 都没有
//!
//! 本模块是 codec（纯函数、零 IO）。`#[test]` 的存在本身就是判据：
//! 若哪天有人把网络、文件或时钟塞进 codec，这些用例会因编译不过 / 需要 runtime
//! 而立刻暴露——与 `adapter/audio_tests.rs` 同一条口径。

use super::audio_control::{
    AudioControlFrame, CONTROL_KIND_BARGE_IN, CONTROL_KIND_VAD_END, CONTROL_KIND_VAD_START,
    decode_control_frame, decode_control_frame_bytes,
};
use serde_json::{Value, json};

/// 读取错误的 `kind` 判别字段（多处共用，避免各写一遍链式取值）
fn error_kind(error: &common::error::Error) -> Option<&str> {
    error
        .field
        .as_ref()
        .and_then(|field| field.get("kind"))
        .and_then(Value::as_str)
}

// ==================== W8 ① · 类型定义层：三个变体全空，无字节位 ====================

/// W8 ①：控制帧类型**没有任何字段位**
///
/// 三个变体都是 unit variant ⇒ 整型只占判别位 1 字节。任何音频载体
/// （`Vec<u8>` / `String` / `Vec<String>` / `serde_json::Value`）一加进来，
/// 尺寸立刻从 1 跳到 24+ —— 这条断言会在**类型定义层**当场变红，
/// 而不是等到某个调用点被 code review 看见。
///
/// 这比「有字段但约定不用」强一档：后者靠自律，前者靠编译器 + 这条断言。
#[test]
fn w8_control_frame_type_has_no_byte_slot() {
    assert_eq!(
        std::mem::size_of::<AudioControlFrame>(),
        1,
        "控制帧只允许有判别位：出现字段即说明音频/正文载体可能被塞进控制面"
    );
}

// ==================== 解码：三个已知 kind 各自命中 ====================

/// 三个已知 kind 各自解码到对应变体，且 `kind()` 能原样回写（线缆口径双向一致）
#[test]
fn decode_maps_each_known_kind() {
    let cases = [
        (CONTROL_KIND_BARGE_IN, AudioControlFrame::BargeIn),
        (CONTROL_KIND_VAD_START, AudioControlFrame::VadStart),
        (CONTROL_KIND_VAD_END, AudioControlFrame::VadEnd),
    ];
    for (kind, expected) in cases {
        let frame = decode_control_frame(&json!({ "kind": kind })).expect("已知 kind 必须可解");
        assert_eq!(frame, expected);
        assert_eq!(frame.kind(), kind, "kind() 必须与线缆取值同源");
    }
}

/// 只有 barge_in 需要取消；VAD 两端只留痕
///
/// 这条同时是对 `requires_cancel()` 的语义锁定：将来把它改成「所有帧都取消」，
/// W3① 的「恰好一次」会立刻被毁掉。
#[test]
fn only_barge_in_requires_cancel() {
    assert!(AudioControlFrame::BargeIn.requires_cancel());
    assert!(!AudioControlFrame::VadStart.requires_cancel());
    assert!(!AudioControlFrame::VadEnd.requires_cancel());
}

// ==================== 解码：非法输入绝不静默降级 ====================

/// 缺 `kind` → `malformed_control_frame`（不是「当 vad_start 处理」）
#[test]
fn decode_missing_kind_is_malformed() {
    let error = decode_control_frame(&json!({ "type": "barge_in" }))
        .expect_err("缺 kind 必须报错，不许静默兜底");
    assert_eq!(error_kind(&error), Some("malformed_control_frame"));
}

/// `kind` 非字符串 → `malformed_control_frame`
#[test]
fn decode_non_string_kind_is_malformed() {
    let error = decode_control_frame(&json!({ "kind": 1 })).expect_err("kind 必须是字符串");
    assert_eq!(error_kind(&error), Some("malformed_control_frame"));
}

/// 顶层不是 object → `malformed_control_frame`
#[test]
fn decode_non_object_is_malformed() {
    let error = decode_control_frame(&json!(["barge_in"])).expect_err("数组不是控制帧");
    assert_eq!(error_kind(&error), Some("malformed_control_frame"));
}

/// 未知 kind → `unknown_control_frame`，且 `field.received` 保留原文供联调定位
///
/// 与 malformed 分开是刻意的：一个是「报文坏了」，一个是「版本不匹配」，
/// 两者处置完全不同，合并成一类会让联调时无法区分该改前端还是改后端。
#[test]
fn decode_unknown_kind_is_distinguishable() {
    let error =
        decode_control_frame(&json!({ "kind": "finish_task" })).expect_err("未知 kind 必须报错");
    assert_eq!(error_kind(&error), Some("unknown_control_frame"));
    let received = error
        .field
        .as_ref()
        .and_then(|field| field.get("received"))
        .and_then(Value::as_str);
    assert_eq!(received, Some("finish_task"), "原文必须留痕");
}

/// 字节入口：非 UTF-8 / 非 JSON 都归 `malformed_control_frame`
#[test]
fn decode_bytes_rejects_garbage() {
    let invalid_utf8 =
        decode_control_frame_bytes(&[0xff, 0xfe, 0x00]).expect_err("非 UTF-8 必须报错");
    assert_eq!(error_kind(&invalid_utf8), Some("malformed_control_frame"));

    let invalid_json = decode_control_frame_bytes(b"{not json").expect_err("非 JSON 必须报错");
    assert_eq!(error_kind(&invalid_json), Some("malformed_control_frame"));

    let ok = decode_control_frame_bytes(br#"{"kind":"barge_in"}"#).expect("合法字节必须可解");
    assert_eq!(ok, AudioControlFrame::BargeIn);
}

/// 旧形态记录：夹带音频键的报文**现在会被拒**（见 `w8_unknown_field_is_rejected_not_ignored`）
///
/// 这条用例保留为差异记录：它原来断言「夹带也被接受、只是进不了类型」，那是
/// 类型层口径；W8 扩到线协议层后口径收紧为「不被接受」，故现在这里断言拒绝，
/// 并同时断言 `decode_control_frame_bytes` 字节入口同样拒绝（入口唯一）。
#[test]
fn extra_audio_keys_never_enter_the_frame() {
    let payload = json!({
        "kind": "barge_in",
        "data_base64": "SUQz",
        "bytes": [1, 2, 3],
    });
    let error = decode_control_frame(&payload).expect_err("夹带字节的报文必须被拒");
    assert_eq!(
        error_kind(&error),
        Some("unexpected_control_frame_field"),
        "类型层 0 字段 + 线协议层严格键集，两道一起挡"
    );

    let bytes_error = decode_control_frame_bytes(br#"{"kind":"barge_in","data_base64":"SUQz"}"#)
        .expect_err("字节入口同样必须拒");
    assert_eq!(
        error_kind(&bytes_error),
        Some("unexpected_control_frame_field")
    );
}
// ==================== W8 · 线协议层：kind 之外的字段一律拒 ====================

/// 读取错误的某个字符串字段（`name` / `received` 等）
fn error_field_str<'a>(error: &'a common::error::Error, key: &str) -> Option<&'a str> {
    error
        .field
        .as_ref()
        .and_then(|field| field.get(key))
        .and_then(Value::as_str)
}

/// W8（线协议层）：夹带音频字节的控制帧必须**在校验期失败**，不许静默流过
///
/// 类型层的「0 字段」只约束解出来的值，不约束进来的报文——若解码忽略未知键，
/// `{"kind":"barge_in","data_base64":"SUQz..."}` 会被当成合法 `BargeIn` 接受，
/// 字节在报文里完整流过一遍却没有任何一处拒绝它。这条用例把那个口子钉死：
/// 未知字段 → `unexpected_control_frame_field`，且在 `field.name` 里点出键名。
///
/// 与 `extra_audio_keys_never_enter_the_frame` 的分工：那条证明「即使被接受也
/// 进不了类型」，这条证明「根本不会被接受」——后者更强，前者保留作差异记录。
#[test]
fn w8_unknown_field_is_rejected_not_ignored() {
    for extra in ["data_base64", "bytes", "audio", "text", "seq", "ts"] {
        let payload = json!({ "kind": "barge_in", extra: "SUQz" });
        let error =
            decode_control_frame(&payload).expect_err("kind 之外的字段必须整帧拒绝，不许静默忽略");
        assert_eq!(
            error_kind(&error),
            Some("unexpected_control_frame_field"),
            "字段 {extra} 必须以 unexpected_control_frame_field 被拒"
        );
        assert_eq!(
            error_field_str(&error, "name"),
            Some(extra),
            "被拒的键名必须留痕，供联调定位是哪个字段塞错了"
        );
    }

    // 空帧（连 kind 都没有）仍归 malformed，不归「未知字段」
    let empty = decode_control_frame(&json!({})).expect_err("空对象不是控制帧");
    assert_eq!(error_kind(&empty), Some("malformed_control_frame"));
}

/// 严格键集不影响合法帧：单字段三形态全部可解（与 V3 构造形态一致）
#[test]
fn single_field_wire_form_is_accepted() {
    let cases = [
        (
            br#"{"kind":"barge_in"}"#.as_slice(),
            AudioControlFrame::BargeIn,
        ),
        (
            br#"{"kind":"vad_start"}"#.as_slice(),
            AudioControlFrame::VadStart,
        ),
        (
            br#"{"kind":"vad_end"}"#.as_slice(),
            AudioControlFrame::VadEnd,
        ),
    ];
    for (bytes, expected) in cases {
        assert_eq!(
            decode_control_frame_bytes(bytes).expect("单字段合法帧必须可解"),
            expected
        );
    }
}
