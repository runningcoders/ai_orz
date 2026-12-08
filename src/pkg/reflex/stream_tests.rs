use super::{GuidanceItem, GuidanceStream};
use crate::models::prompt_builder::ReflexPromptScene;
use crate::pkg::reflex::signal::SensorSignal;

#[test]
fn poll_tune_is_coalesced_and_independent_from_brain_queue() {
    let stream = GuidanceStream::new();
    stream.push(GuidanceItem::from_message("m1", "p1", "t1"));
    stream.push(GuidanceItem::poll_tune(
        SensorSignal::new("game", "state", serde_json::json!({"frame": 1})),
        "change",
        "p1",
        "t1",
    ));
    stream.push(GuidanceItem::poll_tune(
        SensorSignal::new("game", "state", serde_json::json!({"frame": 2})),
        "change-2",
        "p1",
        "t1",
    ));

    // 两类消息互不占位：大脑队列仍有消息，小脑只保留最新一条。
    assert!(stream.has_pending());
    assert!(stream.has_pending_tune());
    assert!(stream.try_start_tune(), "小脑 worker 可独立启动");
    let tune = stream.drain_tune().expect("应有一条调参消息");
    assert_eq!(tune.change_reason.as_deref(), Some("change-2"));
    assert_eq!(
        tune.signal.as_ref().unwrap().payload,
        serde_json::json!({"frame": 2})
    );
    assert!(!stream.has_pending_tune(), "旧调参消息已被最新一条覆盖");
    assert_eq!(
        stream.drain_one().expect("大脑消息不受影响").message_id,
        "m1"
    );
}

#[test]
fn internal_guidance_can_override_scene() {
    // 退出复盘不显式指定：保持旧口径（inline → Review）
    let exit = GuidanceItem::inline("复盘", "p1", "t1");
    assert!(exit.scene.is_none());
    assert!(exit.inline.is_some());

    // 过程中调参升级：显式走 Guidance，不要套用退出复盘的场景词
    let tune = GuidanceItem::inline("调参", "p1", "t1").with_scene(ReflexPromptScene::Guidance);
    assert_eq!(tune.scene, Some(ReflexPromptScene::Guidance));
}

#[test]
fn push_drain_preserves_fifo_order() {
    let stream = GuidanceStream::new();
    stream.push(GuidanceItem::from_message("m1", "p1", "t1"));
    stream.push(GuidanceItem::from_message("m2", "p1", "t1"));
    stream.push(GuidanceItem::from_message("m3", "p2", "t2"));

    let one = stream.drain_one().expect("应有队首");
    assert_eq!(one.message_id, "m1");
    assert_eq!(one.project_id, "p1");
    assert!(one.inline.is_none());

    assert_eq!(stream.drain_one().expect("应有第二条").message_id, "m2");
    assert_eq!(stream.drain_one().expect("应有第三条").message_id, "m3");
    assert!(!stream.has_pending(), "取空后队列应空");
    assert!(stream.drain_one().is_none());
}

#[test]
fn whole_queue_is_drained_at_once() {
    let stream = GuidanceStream::new();
    stream.push(GuidanceItem::from_message("m1", "p1", "t1"));
    stream.push(GuidanceItem::inline("介入一", "p1", "t1"));
    stream.push(GuidanceItem::inline("介入二", "p1", "t1"));
    stream.push(GuidanceItem::from_message("m2", "p1", "t1"));
    stream.push(GuidanceItem::inline("复盘", "p1", "t1"));

    let all = stream.drain_pending();
    assert_eq!(all.len(), 5, "整队一次取空：内联项 + 落库项都带走");
    assert_eq!(
        all.iter()
            .filter(|item| item.is_internal())
            .map(|item| item.inline.as_deref().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec!["介入一", "介入二", "复盘"]
    );
    assert_eq!(
        all.iter()
            .filter(|item| !item.is_internal())
            .map(|item| item.message_id.as_str())
            .collect::<Vec<_>>(),
        vec!["m1", "m2"]
    );
    assert!(!stream.has_pending(), "取空后 worker 不会逐条再起一轮");
    assert!(
        stream.drain_pending().is_empty(),
        "重复 drain 不应取到已消费项"
    );
}

#[test]
fn single_flight_guards_worker_start() {
    let stream = GuidanceStream::new();
    assert!(stream.try_start(), "首个调用者抢到 worker 权");
    assert!(!stream.try_start(), "已有 worker 时不得再起一个");
    assert!(stream.is_running());

    stream.finish();
    assert!(!stream.is_running());
    assert!(stream.try_start(), "worker 结束后可再起一轮");
}

#[test]
fn cursor_advances_monotonically() {
    let stream = GuidanceStream::new();
    assert_eq!(stream.cursor(), (0, String::new()), "初始游标为空");

    stream.advance_cursor(100, "m2");
    assert_eq!(stream.cursor(), (100, "m2".to_string()));

    // 同毫秒按 id 排：更大 id 推进
    stream.advance_cursor(100, "m9");
    assert_eq!(stream.cursor(), (100, "m9".to_string()));

    // 旧消息不得让游标回退（接力时避免重复注入）
    stream.advance_cursor(90, "m99");
    stream.advance_cursor(100, "m1");
    assert_eq!(stream.cursor(), (100, "m9".to_string()), "游标只能前进");

    // 更晚消息正常推进
    stream.advance_cursor(101, "m10");
    assert_eq!(stream.cursor(), (101, "m10".to_string()));
}

#[test]
fn internal_item_carries_inline_body_without_message_id() {
    let item = GuidanceItem::inline("退出复盘指令", "proj-1", "task-9");
    assert!(item.is_internal());
    assert!(item.message_id.is_empty());
    assert_eq!(item.inline.as_deref(), Some("退出复盘指令"));
    assert_eq!(item.project_id, "proj-1");
    assert_eq!(item.task_id, "task-9");

    let db_item = GuidanceItem::from_message("m-1", "proj-1", "task-9");
    assert!(!db_item.is_internal());
    assert_eq!(db_item.message_id, "m-1");
    assert!(db_item.inline.is_none());
}

#[test]
fn guidance_item_carries_vision_parts_through_internal_message() {
    let image = crate::models::cortex_types::ImagePart {
        mime_type: "image/png".to_string(),
        data_base64: "A".repeat(128),
    };
    let item = GuidanceItem::inline("小脑请求介入", "p1", "t1").with_images(vec![image.clone()]);
    assert_eq!(item.images.len(), 1);
    assert_eq!(item.images[0].mime_type, "image/png");
    assert_eq!(item.images[0].data_base64, image.data_base64);

    // 普通落库消息默认不带图，由消费侧按附件解析补齐。
    assert!(
        GuidanceItem::from_message("m1", "p1", "t1")
            .images
            .is_empty()
    );
}
