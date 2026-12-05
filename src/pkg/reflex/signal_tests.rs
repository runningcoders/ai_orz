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
