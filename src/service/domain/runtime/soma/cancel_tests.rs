use super::*;
use std::time::Duration;

#[tokio::test]
async fn cancelled_wakes_waiters_and_is_sticky() {
    let token = CancelToken::new();
    assert!(!token.is_cancelled());

    let waiter = token.clone();
    let task = tokio::spawn(async move {
        waiter.cancelled().await;
    });
    tokio::task::yield_now().await;
    token.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("等待取消超时")
        .expect("任务异常");
    assert!(token.is_cancelled());

    // 已取消后再次等待应立即返回
    tokio::time::timeout(Duration::from_millis(50), token.cancelled())
        .await
        .expect("已取消应立即返回");
}
