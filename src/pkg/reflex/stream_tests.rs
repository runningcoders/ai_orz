use super::{GuidanceItem, GuidanceStream};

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
