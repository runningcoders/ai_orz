use super::*;
use std::time::Duration;

#[test]
fn push_and_recv_keep_fifo_order() {
    let inbox: RunInbox<u32> = RunInbox::new(4, 4);
    assert_eq!(inbox.push(1, Delivery::Latest), InboxPush::Queued);
    assert_eq!(inbox.push(2, Delivery::Latest), InboxPush::Queued);
    assert_eq!(inbox.len(), 2);
    assert_eq!(inbox.try_recv(), Some(1));
    assert_eq!(inbox.drain(), vec![2]);
    assert!(inbox.is_empty());
}

#[test]
fn overflow_drops_oldest_and_counts() {
    let inbox: RunInbox<u32> = RunInbox::new(2, 4);
    assert_eq!(inbox.push(1, Delivery::Latest), InboxPush::Queued);
    assert_eq!(inbox.push(2, Delivery::Latest), InboxPush::Queued);
    assert_eq!(inbox.push(3, Delivery::Latest), InboxPush::DroppedOldest);
    assert_eq!(inbox.overflowed(), 1);
    assert_eq!(inbox.drain(), vec![2, 3]);
}

#[test]
fn lossless_queue_is_priority_and_never_overwritten() {
    let inbox: RunInbox<u32> = RunInbox::new(2, 2);
    assert_eq!(inbox.push(1, Delivery::Latest), InboxPush::Queued);
    assert_eq!(inbox.push(2, Delivery::Latest), InboxPush::Queued);
    // 无损队列独立于普通队列容量，且不会被普通队列溢出影响
    assert_eq!(inbox.push(10, Delivery::Lossless), InboxPush::Queued);
    assert_eq!(inbox.push(11, Delivery::Lossless), InboxPush::Queued);
    assert_eq!(inbox.push(12, Delivery::Lossless), InboxPush::Rejected);
    assert_eq!(inbox.rejected(), 1);
    assert_eq!(inbox.push(3, Delivery::Latest), InboxPush::DroppedOldest);
    assert_eq!(inbox.overflowed(), 1);
    // 无损优先出队（保序），随后才是普通队列（已覆盖最旧 1）
    assert_eq!(inbox.drain(), vec![10, 11, 2, 3]);
}

#[tokio::test]
async fn close_wakes_blocked_recv_and_rejects_push() {
    let inbox: RunInbox<u32> = RunInbox::new(2, 2);
    let waiter = inbox.clone();
    let task = tokio::spawn(async move { waiter.recv().await });
    tokio::task::yield_now().await;
    inbox.close();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("等待关闭超时")
        .expect("任务异常");
    assert_eq!(result, None);
    assert!(inbox.is_closed());
    assert_eq!(inbox.push(9, Delivery::Latest), InboxPush::Closed);
}

#[tokio::test]
async fn recv_returns_queued_signal() {
    let inbox: RunInbox<u32> = RunInbox::new(1, 1);
    let _ = inbox.push(7, Delivery::Latest);
    let got = tokio::time::timeout(Duration::from_secs(1), inbox.recv())
        .await
        .expect("等待信号超时");
    assert_eq!(got, Some(7));
}
