//! 专注浮层实时通道（进程内广播）
//!
//! 链路：思考 / 工具 / 小脑事件 → AOP → `FocusLiveConsumer` → 本模块 broadcast
//! → SSE handler → 前端。
//!
//! 为什么不用消息库：这些是**运行时消息**（思考图的生长过程），断开即丢；
//! 历史可通过思考轨迹查询，落库只会制造一份没人回读的副本。
//!
//! ⚠️ 订阅者晚到就收不到已经发生的事件（broadcast 无回放）。前端重连后由
//! 「当前思考轨迹」兜底，符合「实时图 + 历史轨迹」两层口径。
//!
//! 通道按 `agent_id` 隔离：一个 Agent 的事件流不会挤占另一个 Agent 的缓冲，
//! SSE 端点也不必再先收全量再按字段过滤。
//!
//! 另有**聚合通道**（`subscribe_all` / `publish_all`）：一条订阅收全部 Agent 的事件
//! （订阅即全量，前端按顶层 `agent_id` 分流）。独立静态、独立容量（2048），
//! 不复用 `CHANNELS` 的键空间（别用假 agent_id 当键，会与真 id 相撞）。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio::sync::broadcast;

/// 广播缓冲：单 Agent 一轮思考的事件量远小于此；溢出时丢弃最旧（订阅者收到 Lagged）
const CAPACITY: usize = 512;

/// Agent id → 该 Agent 的广播通道
type Channels = Mutex<HashMap<String, broadcast::Sender<String>>>;

static CHANNELS: OnceLock<Channels> = OnceLock::new();

fn channels() -> &'static Channels {
    CHANNELS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取（或创建）某个 Agent 的广播发送端
fn sender(agent_id: &str) -> broadcast::Sender<String> {
    let mut map = channels()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(agent_id.to_string())
        .or_insert_with(|| broadcast::channel(CAPACITY).0)
        .clone()
}

/// 发布一条已序列化的事件（无订阅者时静默丢弃，与 SSE 语义一致）
///
/// 最后一个订阅者断开后顺手释放该 Agent 的通道：广播缓冲是预分配的，
/// 长期运行时若按历史 Agent 数一直累积，会变成一份无人使用的常驻内存。
pub fn publish(agent_id: &str, json: String) {
    let mut map = channels()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let sender = map
        .entry(agent_id.to_string())
        .or_insert_with(|| broadcast::channel(CAPACITY).0);
    let _ = sender.send(json);
    if sender.receiver_count() == 0 {
        map.remove(agent_id);
    }
}

/// 订阅某个 Agent 的实时事件流
pub fn subscribe(agent_id: &str) -> broadcast::Receiver<String> {
    sender(agent_id).subscribe()
}

/// 聚合通道广播缓冲：聚合面 ≈ N 倍事件量（单 Agent 节奏 × Agent 数），
/// 独立于 per-Agent 的 `CAPACITY`
const ALL_CAPACITY: usize = 2048;

/// 聚合通道（订阅即全量）：独立静态，**不复用 `CHANNELS` 的键空间**
/// （别用假 agent_id 当键 —— 会与真 agent_id 相撞）
static ALL: OnceLock<Mutex<Option<broadcast::Sender<String>>>> = OnceLock::new();

fn all_channel() -> &'static Mutex<Option<broadcast::Sender<String>>> {
    ALL.get_or_init(|| Mutex::new(None))
}

/// 发布一条聚合事件：所有聚合订阅者收到同一份 payload（已脱敏 JSON 原样）
///
/// 无订阅者时直接 return —— 不「建了再删」、零开销：聚合 ring 只在有订阅者期间存在。
pub fn publish_all(json: String) {
    let mut slot = all_channel()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(sender) = slot.as_ref() else {
        return;
    };
    let _ = sender.send(json);
    let no_subscribers = sender.receiver_count() == 0;
    if no_subscribers {
        // 与 per-agent 同口径：最后一个订阅者断开后释放通道，不留常驻 ring
        *slot = None;
    }
}

/// 订阅聚合实时事件流（订阅即全量）：首次订阅时建 channel
pub fn subscribe_all() -> broadcast::Receiver<String> {
    let mut slot = all_channel()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let sender = slot.get_or_insert_with(new_all_channel);
    sender.subscribe()
}

/// 聚合 channel 的唯一分配点（`publish_all` 永不走到这里 —— 无订阅者直接 return）
fn new_all_channel() -> broadcast::Sender<String> {
    #[cfg(test)]
    ALL_CHANNEL_CREATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    broadcast::channel(ALL_CAPACITY).0
}

/// 测试专用：聚合 channel 分配计数（验证「无订阅者时 publish_all 不建 channel」）
#[cfg(test)]
static ALL_CHANNEL_CREATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
fn all_channel_creations_for_test() -> usize {
    ALL_CHANNEL_CREATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// 测试串行锁：聚合通道是进程级静态，pkg / consumer / router 多处的用例共享同一份状态
/// （订阅 / 回收 / 灌满缓冲都会互相干扰），相关用例必须串行执行。
#[cfg(test)]
pub(crate) fn all_channel_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    &LOCK
}

/// 测试辅助：清空聚合通道（调用方必须持有 `all_channel_test_lock`）
#[cfg(test)]
pub(crate) fn reset_all_channel_for_test() {
    *all_channel()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::broadcast::error::TryRecvError;

    #[tokio::test]
    async fn publish_all_without_subscribers_is_noop_and_leaves_no_channel() {
        let _guard = all_channel_test_lock().lock().await;
        reset_all_channel_for_test();
        let before = all_channel_creations_for_test();
        publish_all("{\"x\":1}".to_string());
        assert_eq!(
            all_channel_creations_for_test(),
            before,
            "无订阅者时 publish_all 应直接 return，不建 channel（零开销）"
        );
        assert!(
            all_channel().lock().unwrap().is_none(),
            "无订阅者时 publish_all 不得留下常驻 ring"
        );
    }

    #[tokio::test]
    async fn subscribe_all_receives_published_json() {
        let _guard = all_channel_test_lock().lock().await;
        reset_all_channel_for_test();
        let mut rx = subscribe_all();
        publish_all("{\"agent_id\":\"a1\"}".to_string());
        assert_eq!(rx.try_recv().unwrap(), "{\"agent_id\":\"a1\"}");
    }

    #[tokio::test]
    async fn subscribe_all_capacity_is_2048_independent_of_per_agent_512() {
        let _guard = all_channel_test_lock().lock().await;
        reset_all_channel_for_test();
        let mut rx = subscribe_all();
        // 硬编码 2048：若误用 per-agent 的 512 容量，第 513 条即溢出 → 首条 Lagged
        for i in 0..2048 {
            publish_all(format!("e{i}"));
        }
        // 2048 条一条不丢
        for i in 0..2048 {
            assert_eq!(rx.try_recv().unwrap(), format!("e{i}"));
        }
        // 聚合容量必须大于 per-agent 的 512
        const _: () = assert!(ALL_CAPACITY > CAPACITY);
    }

    #[tokio::test]
    async fn publish_all_recycles_channel_when_receiver_count_drops_to_zero() {
        let _guard = all_channel_test_lock().lock().await;
        reset_all_channel_for_test();
        let rx = subscribe_all();
        assert!(all_channel().lock().unwrap().is_some());
        drop(rx);
        publish_all("after-drop".to_string());
        assert!(
            all_channel().lock().unwrap().is_none(),
            "receiver_count() 回 0 后应回收聚合通道（同 per-agent 口径）"
        );
    }

    #[tokio::test]
    async fn aggregate_channel_is_isolated_from_per_agent_channels() {
        let _guard = all_channel_test_lock().lock().await;
        reset_all_channel_for_test();
        let mut aggregate_rx = subscribe_all();
        let mut per_agent_rx = subscribe("agent-iso-live-all-test");

        publish(
            "agent-iso-live-all-test",
            "{\"who\":\"per-agent\"}".to_string(),
        );
        assert_eq!(per_agent_rx.try_recv().unwrap(), "{\"who\":\"per-agent\"}");
        assert!(matches!(aggregate_rx.try_recv(), Err(TryRecvError::Empty)));

        publish_all("{\"who\":\"aggregate\"}".to_string());
        assert_eq!(aggregate_rx.try_recv().unwrap(), "{\"who\":\"aggregate\"}");
        assert!(matches!(per_agent_rx.try_recv(), Err(TryRecvError::Empty)));
    }
}
