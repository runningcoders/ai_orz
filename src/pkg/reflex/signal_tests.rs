use super::*;
use serde_json::json;

/// 一段长度足够、只含 base64 字符的伪图像载荷。
fn b64(seed: char) -> String {
    seed.to_string().repeat(128)
}

#[test]
fn images_reads_data_url_anywhere() {
    let signal = SensorSignal::new(
        "screen",
        "frame",
        json!({ "nested": { "shot": format!("data:image/png;base64,{}", b64('A')) } }),
    );
    let images = signal.images();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].mime_type, "image/png");
    assert_eq!(images[0].data_base64, b64('A'));
}

#[test]
fn images_reads_image_part_object_and_openai_shape() {
    let signal = SensorSignal::new(
        "screen",
        "frame",
        json!({
            "part": { "mime_type": "image/jpg", "data_base64": b64('B') },
            "openai": {
                "type": "image_url",
                "image_url": { "url": format!("data:image/webp;base64,{}", b64('C')) }
            }
        }),
    );
    let images = signal.images();
    assert_eq!(images.len(), 2);
    // image/jpg 归一化到标准 MIME。
    let by_payload = |seed: char| {
        images
            .iter()
            .find(|image| image.data_base64 == b64(seed))
            .expect("对应载荷的图片应存在")
    };
    assert_eq!(by_payload('B').mime_type, "image/jpeg");
    assert_eq!(by_payload('C').mime_type, "image/webp");
}

#[test]
fn images_accept_bare_base64_only_under_image_keys() {
    let signal = SensorSignal::new(
        "screen",
        "frame",
        json!({
            "screenshot": b64('D'),
            "log": b64('E'),
        }),
    );
    let images = signal.images();
    assert_eq!(images.len(), 1, "非图像键下的裸 base64 不应被认成图片");
    assert_eq!(images[0].mime_type, "image/png");
    assert_eq!(images[0].data_base64, b64('D'));
}

#[test]
fn images_dedupe_and_cap_per_signal() {
    let duplicated = format!("data:image/png;base64,{}", b64('F'));
    let signal = SensorSignal::new(
        "screen",
        "frame",
        json!([
            duplicated,
            duplicated,
            format!("data:image/png;base64,{}", b64('G')),
            format!("data:image/png;base64,{}", b64('H')),
            format!("data:image/png;base64,{}", b64('I')),
            format!("data:image/png;base64,{}", b64('J')),
        ]),
    );
    let images = signal.images();
    assert_eq!(images.len(), MAX_IMAGES_PER_SIGNAL);
    let unique: std::collections::HashSet<_> = images
        .iter()
        .map(|image| image.data_base64.as_str())
        .collect();
    assert_eq!(unique.len(), images.len(), "同帧重复图片要去重");
}

#[test]
fn images_skip_disallowed_mime_and_non_base64() {
    let signal = SensorSignal::new(
        "screen",
        "frame",
        json!({
            "svg": format!("data:image/svg+xml;base64,{}", b64('K')),
            "text": "data:image/png;base64,not_base64!!",
            "ok": format!("data:image/png;base64,{}", b64('L')),
        }),
    );
    let images = signal.images();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].data_base64, b64('L'));
}

#[test]
fn data_url_round_trips_mime_and_payload() {
    let image = ImagePart {
        mime_type: "image/png".to_string(),
        data_base64: b64('M'),
    };
    assert_eq!(
        data_url(&image),
        format!("data:image/png;base64,{}", b64('M'))
    );
}

// ── 视频帧入站（游戏模式 P0）：形态 A = 外部抽帧塞进 poll 响应，零内核改动 ──
//
// 这三条测试是本单的「最小闭环」固化物：它们只调用**既有**的
// `SensorSignal::images()`，不引入任何新字段/新分支，用来证明
// 「外部抽帧 → poll payload → images() → 小脑/大脑」这条链路
// 在框架侧**已经成立**，视频侧不需要改 reflex 内核。

/// 外部抽帧工具把帧塞进 poll 响应后，`payload_pointer` 抠出的载荷
/// 必须能被 `images()` 直接读到（这是形态 A 的判据）。
#[test]
fn video_frame_via_poll_payload_reaches_images() {
    // 模拟外部抽帧工具的响应体（形如 { "body": { "state": {...} } }），
    // poll 的 payload_pointer = "/body/state" 抠出下面这段。
    let tool_response = json!({
        "body": {
            "state": {
                "scene": "battle",
                "hp": 34,
                // 抽帧工具产出的当前帧（data URL：键名无关，必被识别）
                "frame": format!("data:image/jpeg;base64,{}", b64('F')),
            }
        }
    });
    let payload = tool_response
        .pointer("/body/state")
        .cloned()
        .expect("payload_pointer 必须命中");
    let signal = SensorSignal::new("video", "frame", payload);

    let images = signal.images();
    assert_eq!(images.len(), 1, "一帧应被识别为 1 张图");
    assert_eq!(images[0].mime_type, "image/jpeg");
    assert_eq!(images[0].data_base64, b64('F'));
}

/// 单帧上限沿用 `MAX_IMAGES_PER_SIGNAL`（= 4）：抽帧工具多塞图会被截断，
/// 不是「一批 4 帧」，而是「一帧最多 4 图」。
#[test]
fn video_frame_respects_single_frame_image_cap() {
    let frames: Vec<String> = ['1', '2', '3', '4', '5', '6']
        .iter()
        .map(|s| format!("data:image/png;base64,{}", b64(*s)))
        .collect();
    let signal = SensorSignal::new("video", "frame", json!({ "frames": frames }));
    assert_eq!(signal.images().len(), MAX_IMAGES_PER_SIGNAL);
    assert_eq!(MAX_IMAGES_PER_SIGNAL, 4);
}

/// 非游戏模式（game_id 为空）天然早退，不需要任何新分支：
/// 产物没有可加载内容时 `has_loadable_content()` 为 false，
/// `decide_inner` 的既有守卫直接 return None（帧再多也不决策）。
#[test]
fn non_game_mode_short_circuits_before_touching_frames() {
    use crate::models::reflex_artifact::ReflexArtifact;

    let non_game = ReflexArtifact::default();
    assert!(
        !non_game.has_loadable_content(),
        "无 game_id 且无 skills 时必须是「不可加载」，这是非游戏模式的唯一判据"
    );

    // 反证：只要 game_id 非空，判据翻转 —— 游戏模式的充分条件就是 game_id 非空。
    let game = ReflexArtifact {
        game_id: "demo-game".to_string(),
        ..Default::default()
    };
    assert!(game.has_loadable_content());
}

/// 帧信任边界（R4）：脏帧不得让快通道失败，只被静默跳过。
/// 外部生产者送来的非法 MIME / 非 base64 / 超长内容一律不进入 images()。
#[test]
fn untrusted_frame_payloads_are_dropped_not_fatal() {
    let signal = SensorSignal::new(
        "video",
        "frame",
        json!({
            "frame": "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",   // 非白名单 MIME
            "junk": "not-base64-at-all-!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!",
            "too_short": "data:image/png;base64,QUJD",                 // 短于阈值
        }),
    );
    // 不 panic、不报错，只是读不到图 —— 快通道不因一张脏图失败。
    assert!(signal.images().is_empty());
}
