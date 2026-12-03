use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use crate::pkg::RequestContext;
use crate::pkg::priority_queue::{PriorityQueue, RankedEntry};
use async_trait::async_trait;
use common::error::Result;

use super::EventQueue;

/// AOP 队列条目。排序/去重/惰性失效由基础 [`PriorityQueue`] 负责，
/// 这里只放场景字段：`order_key` 门闩、`attempt` 退避计数、`not_before` 最早出队时刻。
#[derive(Debug, Clone)]
struct EventRef {
    event_id: String,
    order_key: String,
    priority: u8,
    created_at: i64,
    /// 本事件被消费的**累计次数**：入队即 1，每次 `nack` 自增（`ack` 后随事件消亡，无需持久化）
    attempt: u32,
    /// 本事件是否走了「同 key 门闩」
    ///
    /// 由入队方法决定：`enqueue`（订阅声明了 `ordered`）为 true，整条留在
    /// `gates[order_key]`；`enqueue_ungated` 为 false，进 global 堆。
    ///
    /// ⚠️ **为什么必须记住**：`ack`/`nack` 只能看到「这个事件的 order_key 是什么」，
    /// 看不到它进的是哪条路。而**一个消费者只有一个队列**，`order_key` 又是事件侧
    /// 的值 —— 同一消费者下不同订阅的事件完全可能带同一个 key。若不区分，
    /// ungated 事件的 ack 会去 pop gated 队列的后继并提前放行它（`ordered` 的
    /// 串行保证被悄悄绕过），ungated 事件的 nack 则会给该 key 打上「门闩占用」
    /// 却再无 gated 事件能解开它（该 key 永久饥饿）。
    gated: bool,
    /// 最早可出队时刻（epoch 毫秒；`0` = 立即可取）。仅 `nack` 重投时设置（per-event 指数退避）。
    /// 同 key 新消息催促会把它归零（见 `clear_backoff_for_order_key`）。
    not_before: i64,
    /// 最近一次「开始消费」的时刻（epoch 毫秒；`dequeue_next` 写入）。
    /// 与 `nudged_at` 比较可判断催促是否发生在这次消费之后 —— 只有「新鲜」的催促
    /// 才在 `nack` 时兑现一次免退避，避免快速失败场景变成无间隔紧循环。
    consumed_at: i64,
}

impl RankedEntry for EventRef {
    type Rank = (u8, Reverse<i64>);
    fn key(&self) -> &str {
        &self.event_id
    }
    fn rank(&self) -> Self::Rank {
        (self.priority, Reverse(self.created_at))
    }
}

/// 队列内部状态。所有字段由同一把 `Mutex` 保护，无需 `UnsafeCell`。
#[derive(Debug, Default)]
struct AopState {
    /// 全局待出队堆：**只放 ungated 事件**（Agent 消息不经过这里）
    global: PriorityQueue<EventRef>,
    /// 同 key 有序队列：整条都留在这里；只有空闲 key 的队首可被 worker 取走
    gates: HashMap<String, PriorityQueue<EventRef>>,
    /// 事件载荷（含在飞事件；只在 `ack` 时移除，`contains` / 监控页以此为准）
    events: HashMap<String, serde_json::Value>,
    /// 已出队、正在消费的事件：event_id → (条目, order_key)
    in_progress: HashMap<String, (EventRef, String)>,
    /// order_key → 当前是否有事件占用门闩
    has_active_message: HashMap<String, bool>,
    /// order_key → 最近一次「同 key 新消息催促」的时刻（epoch 毫秒）。
    /// 只在 gated 入队时写入；gated 事件的 `nack` / `ack` 消费并清除。
    /// 这是催促时效性的另一半：入队时清 global 堆够不到仍在 `in_progress` 的事件，
    /// 时间戳接力到它的 `nack`，兑现一次性免退避。
    nudged_at: HashMap<String, i64>,
}

#[derive(Debug)]
pub struct InMemoryEventQueue {
    state: Mutex<AopState>,
    /// 重试退避参数（生产默认 15s 起、5min 封顶，取值理由见常量处；测试注入毫秒级以保持用例速度）
    backoff_base_ms: i64,
    backoff_max_ms: i64,
}

impl Default for InMemoryEventQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryEventQueue {
    /// 获取队列内部锁，**poison 自动恢复**。
    ///
    /// 为什么必须恢复：std `Mutex` 在持锁任务 panic 后会**永久 poison**，之后所有
    /// `lock()` 都返回 `Err`。本队列是「一个消费者一个实例」，一旦 poison，该消费者的
    /// 消费链路就此**永久死亡**（awakening 侧表现为 `dequeue error: ... poisoned lock:
    /// another task failed inside` 死循环，用户侧表现为「发消息没响应」）。
    ///
    /// 这里锁保护的是各 `HashMap` / `PriorityQueue` 的 insert/remove/pop —— 单次操作要么
    /// 完成、要么不改变结构，**不存在跨多步的半更新不变式**，故 panic 后取回内部 guard
    /// 继续访问是安全的。真正的修复是消灭持锁 panic 源（见 `get_event` 的完整 payload
    /// 返回），本恢复是「即便将来又踩到别的 panic，也不至于把整个消费者拖死」的第二道防线。
    fn lock_guard(&self) -> MutexGuard<'_, AopState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn new() -> Self {
        Self::with_backoff_policy(RETRY_BACKOFF_BASE_MS, RETRY_BACKOFF_MAX_MS)
    }

    /// 以自定义退避参数构造（仅测试用：毫秒级退避换取用例速度）
    pub fn with_backoff_policy(base_ms: i64, max_ms: i64) -> Self {
        Self {
            state: Mutex::new(AopState::default()),
            backoff_base_ms: base_ms,
            backoff_max_ms: max_ms,
        }
    }

    /// 入队本体。`gated = true` 时事件带非空 `order_key` 即整条进「同 key FIFO
    /// 队列」（队首可出队，其余等前一条 ack）；`gated = false` 时无视
    /// `order_key` 直进 global 堆，按 `(priority, created_at)` 排序 —— 供**未声明
    /// `ordered`** 的订阅走（门闩是订阅者的 opt-in，见设计稿 §4.1）。
    async fn do_enqueue(
        &self,
        ctx: RequestContext,
        event: serde_json::Value,
        gated: bool,
    ) -> Result<()> {
        let mut state = self.lock_guard();

        let event_id = event
            .get("event_id")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        let order_key = event
            .get("order_key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let priority = event.get("priority").and_then(|v| v.as_u64()).unwrap_or(0) as u8;

        let created_at = event
            .get("created_at")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

        // 只有在真正进门闩时 `gated` 才成立：空 key 的事件即使在 gated 订阅下
        // 也是直进堆（没有 key 就没有同串行的对象）。
        let gate = gated && !order_key.is_empty();

        let event_ref = EventRef {
            event_id: event_id.clone(),
            order_key: order_key.clone(),
            priority,
            created_at,
            // 首次取出消费即 attempt == 1（`nack` 时自增）
            attempt: 1,
            not_before: 0,
            gated: gate,
            consumed_at: 0,
        };

        if state.events.contains_key(&event_id) {
            return Ok(());
        }

        // 同 key 又来一条消息 = 用户在催促：记下时刻，并立刻解冻已在退避的队首。
        // 若队首仍在 `in_progress`（不在 global 堆里），清退避够不到它 —— 时间戳留给
        // `nack` 兑现一次性免退避（见 `nack`），补上催促的时效性缺口。
        // 只清 `not_before` / 记时刻，不动门闩与 attempt —— 串行仍由 ack 释放，重试计数不丢。
        // ungated 事件不触发：门闩是订阅者 opt-in，不能被旁路事件影响。
        if gate {
            let nudge_at = now_ms();
            state.nudged_at.insert(order_key.clone(), nudge_at);
            let cleared = Self::clear_backoff_for_order_key(&mut state, &order_key, nudge_at);
            if cleared > 0 {
                crate::log_info!(
                    ctx,
                    "aop_queue",
                    "nudge clears retry backoff: order_key={}, cleared={}",
                    order_key,
                    cleared
                );
            }
        }

        state.events.insert(event_id.clone(), event);

        if gate {
            // Agent 消息整条留在自己的 key 队列里，不放进 global：
            // worker 出队时只扫「空闲 key 的队首」，忙碌 Agent 的消息安静等待，
            // 不走 Err → nack → 退避重投。global 只承载 ungated 事件。
            state.gates.entry(order_key).or_default().upsert(event_ref);
        } else {
            state.global.upsert(event_ref);
        }

        Ok(())
    }

    /// 催促的「立即可见」一半：把该 key 下所有尚在退避的 gated 条目归零。
    ///
    /// 正常情况下一个 key 只会有一个退避条目（nack 后的门闩持有者），其余在同 key
    /// 的 `gates` 队列里等 ack、没有退避。这里仍按集合处理，避免对未来多条目场景
    /// 漏清。调用前须持锁。
    ///
    /// ⚠️ 只覆盖「已在 global 堆退避」的事件；仍在 `in_progress` 的事件由
    /// `nudged_at` 时间戳接力，在随后的 `nack` 里兑现一次性免退避。
    fn clear_backoff_for_order_key(state: &mut AopState, order_key: &str, now: i64) -> usize {
        let mut cleared = 0;
        // gated 事件整条留在 key 队列里（含退避中的队首），催促只清这个 key。
        if let Some(queue) = state.gates.get_mut(order_key) {
            for event_id in queue.keys() {
                // `not_before` 不参与 rank ⇒ 原地改载荷，seq 与堆项都不动，
                // 同 key 的 FIFO 顺序不受影响。
                queue.update_entry(&event_id, |event_ref| {
                    if event_ref.not_before > now {
                        event_ref.not_before = 0;
                        cleared += 1;
                    }
                });
            }
        }
        cleared
    }

    /// 收集各 order_key 的待处理数量统计。调用前须持锁。
    fn collect_order_key_stats(state: &AopState) -> Vec<super::OrderKeyStats> {
        let mut stats = Vec::new();
        for (order_key, queue) in state.gates.iter() {
            let pending = queue.len();
            if pending > 0 {
                stats.push(super::OrderKeyStats {
                    order_key: order_key.clone(),
                    pending_count: pending,
                });
            }
        }
        stats.sort_by_key(|x| std::cmp::Reverse(x.pending_count));
        stats
    }

    /// 查找最老事件的年龄（秒）。调用前须持锁。
    fn find_oldest_event_age(state: &AopState) -> Option<u64> {
        use std::time::{SystemTime, UNIX_EPOCH};

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        state
            .events
            .values()
            .filter_map(|e| e.get("created_at").and_then(|v| v.as_i64()))
            .min()
            .map(|oldest| (now - oldest) as u64)
    }

    /// 出队公共收尾：注入 attempt、记消费时刻、挪进 `in_progress`。
    /// 只改返回的副本，不改 `events` 里那份（监控页展示的是原始事件）。
    fn start_consume(
        state: &mut AopState,
        event_id: String,
        mut event_ref: EventRef,
        event: &serde_json::Value,
        now: i64,
        order_key: String,
    ) -> serde_json::Value {
        let mut cloned_event = event.clone();
        if let Some(obj) = cloned_event.as_object_mut() {
            obj.insert(
                "attempt".to_string(),
                serde_json::Value::from(event_ref.attempt),
            );
        }
        event_ref.consumed_at = now;
        state.in_progress.insert(event_id, (event_ref, order_key));
        cloned_event
    }
}

/// per-event 重试退避：第 `attempt` 次消费失败重投前的静默时长（毫秒）
///
/// 指数递增：`base << (attempt - 2)`，封顶 `max_ms`。
/// `attempt` 由 `nack` 自增后传入（首次重投 attempt == 2 → base）。
/// 次数上限**不在队列层**：是否继续重试由消费者的 `decide_retry` 回答
/// （默认：永久性错误码 → 放弃；累计 8 次 → 放弃）。
///
/// ⚠️ **取值不是手感挑的，是被「Agent 忙」这个真实失败形态倒逼出来的**
/// （2026-10-18 从 1s / 60s 上调到这里）：
/// 消息消费失败最常见的原因是 `try_set_busy` 抢占失败 → `[conflict] Agent is busy`，
/// 消息本身没坏、只是来早了。而 Agent 处理一条消息动辄几分钟，**退避窗口必须
/// 长于一次典型处理时长**，否则 8 次机会会在它忙完之前全部耗尽 → `Discard`
/// → 业务侧永久丢失（丢的是「任务完成通知」这类没人再补发的消息）。
///
/// 15s 起步 + 5min 封顶下 8 次尝试的完整窗口 ≈ 17.8 分钟
/// （15s→30s→1m→2m→4m→5m→5m；护栏 `retry_backoff_window_covers_agent_busy_round`
/// 把这个区间钉死，改任一个常量都会在那里失败）。
///
/// ⚠️ **代价（已知且接受）**：gated 事件 `nack` 后回到自己的 key 队列队首并退避，
/// 所以退避窗口就是同一 Agent 后继消息的最长等待。但同 key 又来一条消息时视为
/// 用户在「催促」，入队会把这份退避立即清零（见 [`Self::clear_backoff_for_order_key`]）。
/// 忙碌 / 上下文不匹配的消息走**出队门禁**安静等待，不占 nack/退避这条路径。
///
/// ⚠️ **催促的时效性**：入队时清退避只覆盖「已在 key 队列退避」的事件。若旧事件
/// 当时仍在 `in_progress`，入队会记下催促时刻（`nudged_at`），它随后失败 `nack`
/// 时若确认催促晚于本次消费开始，就免这一次退避。一次催促只兑现一次，之后没有
/// 新催促就照常指数退避 —— 既补上时效性缺口，又不让快速失败变成无间隔紧循环。
const RETRY_BACKOFF_BASE_MS: i64 = 15_000;
const RETRY_BACKOFF_MAX_MS: i64 = 300_000;

/// 出队时在同一个 order_key 内向后跳过「门禁拒绝」条目的最大深度。
///
/// 仅用于防止队首阻塞（见 `dequeue_next_filtered`）：Reflex 模式下异上下文消息
/// 留在队里但不应挡住后续本上下文消息。取 64 兼顾正确性与忙碌 Agent 长队列的扫描成本。
const MAX_GATE_HEAD_SCAN: usize = 64;

fn retry_backoff_ms(base_ms: i64, max_ms: i64, attempt: u32) -> i64 {
    let shift = attempt.saturating_sub(2).min(6);
    (base_ms << shift).min(max_ms)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[async_trait]
impl EventQueue for InMemoryEventQueue {
    async fn enqueue(&self, ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        self.do_enqueue(ctx, event, /* gated */ true).await
    }

    async fn enqueue_ungated(&self, ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        self.do_enqueue(ctx, event, /* gated */ false).await
    }

    async fn enqueue_batch(
        &self,
        ctx: RequestContext,
        events: Vec<serde_json::Value>,
    ) -> Result<()> {
        for event in events {
            self.enqueue(ctx.clone(), event).await?;
        }
        Ok(())
    }

    async fn dequeue_next(&self, ctx: RequestContext) -> Result<Option<serde_json::Value>> {
        self.dequeue_next_filtered(ctx, &|_| true).await
    }

    async fn dequeue_next_filtered(
        &self,
        _ctx: RequestContext,
        can_take: &(dyn for<'a> Fn(&'a serde_json::Value) -> bool + Send + Sync),
    ) -> Result<Option<serde_json::Value>> {
        let mut state = self.lock_guard();
        let now = now_ms();

        // ① ungated 事件仍在 global：`pop_where` 会把退避中的条目临时摘出、
        // 遍历结束后原样放回 —— 它们不阻塞堆里已到期的后继事件。
        //
        // ⚠️ 被门禁拒绝的条目**不能立刻 upsert 回堆**：它仍是堆顶，下一轮
        // `pop_where` 会再次弹出它，形成「拒绝 → 放回 → 再弹出」的自旋，
        // 且全程持锁，会把该队列的所有 worker 一起拖死。这里改为先把本轮
        // 到期的候选依次弹出，遇到第一条放行的立即返回，其余拒绝项在遍历
        // 结束后统一放回（rank 不变，FIFO/优先级都不受影响）。
        let mut deferred = Vec::new();
        let mut picked = None;
        while let Some((event_id, event_ref)) = state
            .global
            .pop_where(&|event_ref| event_ref.not_before <= now)
        {
            let Some(event) = state.events.get(&event_id).cloned() else {
                // 事件体已消失（ack 竞态窗口）：丢弃该条目，继续扫堆
                continue;
            };
            if can_take(&event) {
                picked = Some((event_id, event_ref, event));
                break;
            }
            deferred.push(event_ref);
        }
        for event_ref in deferred {
            state.global.upsert(event_ref);
        }
        if let Some((event_id, event_ref, event)) = picked {
            return Ok(Some(Self::start_consume(
                &mut state,
                event_id,
                event_ref,
                &event,
                now,
                String::new(),
            )));
        }

        // ② gated 事件不进 global：从**空闲 key** 里取第一条门禁放行的条目。
        //
        // ⚠️ 门禁拒绝的是**单条事件**（如 Reflex 模式下其他上下文的消息），不是整个
        // key。若照严格 FIFO「队首被拒就整 key 跳过」，排在它后面的本上下文消息会被
        // 永久挡住 —— 该 Agent 的消息全部饥饿，直到模式回退。因此这里在 key 内向后
        // 跳过被拒条目，跳过的条目原样放回（rank 不变）。队首**仍在退避**的 key 保持不变，
        // 整 key 等待，避免打乱重试顺序。
        let mut candidates = Vec::new();
        let mut skipped: Vec<(String, EventRef)> = Vec::new();
        {
            // 拆字段借用：同时需要改 gates、读 has_active_message / events。
            let AopState {
                gates,
                has_active_message,
                events,
                ..
            } = &mut *state;
            for (order_key, queue) in gates.iter_mut() {
                if has_active_message.get(order_key).copied().unwrap_or(false) {
                    continue;
                }
                // 队首退避中：整 key 等待（严格 FIFO），不向后扫描
                if queue.peek().is_none_or(|(_, head)| head.not_before > now) {
                    continue;
                }
                // 扫描深度上限：正常退避 / 忙时门禁是整 key 一致的，扫不出一条也不会
                // 有收益；真正按条拒绝的只有 Reflex 上下文，排在前面的异上下文消息很少。
                for _ in 0..MAX_GATE_HEAD_SCAN {
                    let Some((event_id, event_ref)) = queue.peek() else {
                        break;
                    };
                    if event_ref.not_before > now {
                        break;
                    }
                    let Some(event) = events.get(&event_id) else {
                        // 事件体已消失（ack 竞态窗口）：摘除该条目，继续看下一条
                        queue.pop_where(&|r| r.event_id == event_id);
                        continue;
                    };
                    if can_take(event) {
                        candidates.push((order_key.clone(), event_id, event_ref.rank()));
                        break;
                    }
                    let Some((_, rejected)) = queue.pop_where(&|r| r.event_id == event_id) else {
                        break;
                    };
                    skipped.push((order_key.clone(), rejected));
                }
            }
        }
        // 扫描期间摘下的被拒条目原样放回（rank 未变，FIFO/优先级都不受影响）
        for (order_key, event_ref) in skipped {
            state.gates.entry(order_key).or_default().upsert(event_ref);
        }
        // 与 global 同口径：priority 高、created_at 早的优先。
        candidates.sort_by_key(|c| std::cmp::Reverse(c.2));
        let Some((order_key, event_id, _)) = candidates.into_iter().next() else {
            return Ok(None);
        };
        let Some((_, event_ref)) = state
            .gates
            .get_mut(&order_key)
            .and_then(|queue| queue.pop_where(&|r| r.event_id == event_id))
        else {
            return Ok(None);
        };
        let Some(event) = state.events.get(&event_id).cloned() else {
            return Ok(None);
        };
        state.has_active_message.insert(order_key.clone(), true);
        Ok(Some(Self::start_consume(
            &mut state, event_id, event_ref, &event, now, order_key,
        )))
    }

    /// 见 trait 文档。`events` 只在 `ack` 时移除 ⇒ 本查询同时覆盖三种在飞形态：
    /// 等待出队、退避重试中（`not_before` 未到）、正在消费（已挪进 `in_progress`）。
    fn contains(&self, event_id: &str) -> bool {
        let state = self.lock_guard();
        state.events.contains_key(event_id)
    }

    async fn ack(&self, _ctx: RequestContext, event_id: &str) -> Result<()> {
        let mut state = self.lock_guard();

        let Some((event_ref, _order_key)) = state.in_progress.remove(event_id) else {
            return Ok(());
        };

        state.events.remove(event_id);

        // ⚠️ 只有走门闩进来的事件碰门闩状态；ungated 事件即使带着同一个
        // `order_key`，也与相邻小贴士/latch 无关（详见 `EventRef::gated`）。
        if !event_ref.gated {
            return Ok(());
        }
        let order_key = event_ref.order_key.clone();
        // 在飞事件已收尾，此前记下的催促不再指向它。
        state.nudged_at.remove(&order_key);

        // gated 事件整条留在 key 队列里：ack 只释放「在飞」标记，队首天然变成
        // 下一个可取的候选，不需要再往 global 搬运。
        if state
            .gates
            .get(&order_key)
            .is_some_and(|queue| queue.is_empty())
        {
            state.gates.remove(&order_key);
        }
        state.has_active_message.remove(&order_key);
        Ok(())
    }

    async fn nack(&self, _ctx: RequestContext, event_id: &str) -> Result<()> {
        let mut state = self.lock_guard();

        let Some((mut event_ref, order_key)) = state.in_progress.remove(event_id) else {
            return Ok(());
        };

        // 重投：累计消费次数自增 → 下次出队时封套里的 `attempt` 即新值
        event_ref.attempt = event_ref.attempt.saturating_add(1);

        // 催促兑现：仅当「同 key 新消息」发生在这次消费开始之后，才免这一次退避。
        // 入队时已在退避的事件已由 `clear_backoff_for_order_key` 兑现，随后重新消费
        // 时 `consumed_at` 晚于催促时刻，这里自然不会再免 —— 一次催促只兑现一次。
        // 无论是否命中都清标记：没有新催促就恢复指数退避，避免快速失败变紧循环。
        let nudged = event_ref.gated
            && state
                .nudged_at
                .get(&order_key)
                .is_some_and(|&at| at > event_ref.consumed_at);
        if event_ref.gated {
            state.nudged_at.remove(&order_key);
        }

        // per-event 指数退避：第 n 次重试前先静默 `retry_backoff_ms(attempt)`，
        // 期间 `dequeue_next` 跳过它（不阻塞同堆其他事件）。
        let now = now_ms();
        event_ref.not_before = if nudged {
            now
        } else {
            now + retry_backoff_ms(self.backoff_base_ms, self.backoff_max_ms, event_ref.attempt)
        };

        if event_ref.gated {
            // 回到自己的 key 队列队首（created_at 不变 ⇒ FIFO 位置不变）；
            // 退避期间出队扫描会跳过该 key，后继也不放行。
            state.has_active_message.remove(&order_key);
            state.gates.entry(order_key).or_default().upsert(event_ref);
        } else {
            state.global.upsert(event_ref);
        }
        // ⚠️ 同一 key 上的 ungated 事件**不写**这个标记：它不是从 key 队列出来的，
        // 没有一个 gated 的 ack 能为它收尾 → 一旦写上就再没人解开，该 key 的
        // gated 后继永远不会被放行（永久饥饿）。
        Ok(())
    }

    fn len(&self) -> usize {
        self.lock_guard().events.len()
    }

    fn in_progress_count(&self) -> usize {
        self.lock_guard().in_progress.len()
    }

    fn recover(&self, _ctx: RequestContext) -> Result<usize> {
        Ok(0)
    }

    fn clear(&self) {
        *self.lock_guard() = AopState::default();
    }

    fn stats(&self) -> super::QueueStats {
        let state = self.lock_guard();
        super::QueueStats {
            pending_count: state.events.len().saturating_sub(state.in_progress.len()),
            in_progress_count: state.in_progress.len(),
            order_keys: Self::collect_order_key_stats(&state),
            oldest_event_age_secs: Self::find_oldest_event_age(&state),
        }
    }

    fn query_events(&self, filter: super::EventQueryFilter) -> Vec<super::EventSummary> {
        let state = self.lock_guard();
        let mut results: Vec<super::EventSummary> = Vec::new();

        // 收集所有事件
        for (event_id, event) in state.events.iter() {
            let order_key = event
                .get("order_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // 应用 order_key 过滤
            if let Some(ref ok) = filter.order_key
                && &order_key != ok
            {
                continue;
            }

            let status = if state.in_progress.contains_key(event_id) {
                super::EventStatus::Processing
            } else {
                super::EventStatus::Pending
            };

            // 应用 status 过滤
            if let Some(ref s) = filter.status
                && *s != status
            {
                continue;
            }

            let event_kind = event
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();

            let priority = event.get("priority").and_then(|v| v.as_u64()).unwrap_or(0) as u8;

            let created_at = event
                .get("created_at")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);

            results.push(super::EventSummary {
                event_id: event_id.clone(),
                event_kind,
                order_key,
                priority,
                created_at,
                status,
            });
        }

        // 按 created_at 降序排序（最新的在前）
        results.sort_by_key(|x| std::cmp::Reverse(x.created_at));

        // 应用分页
        results
            .into_iter()
            .skip(filter.offset)
            .take(filter.limit)
            .collect()
    }

    fn get_event(&self, event_id: &str) -> Option<super::EventDetail> {
        let state = self.lock_guard();

        let event = state.events.get(event_id)?;
        let event_json = event.clone();

        let order_key = event_json
            .get("order_key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let status = if state.in_progress.contains_key(event_id) {
            super::EventStatus::Processing
        } else {
            super::EventStatus::Pending
        };

        let event_kind = event_json
            .get("kind")
            .and_then(|v| v.as_str())
            .or_else(|| event_json.get("message_id").map(|_| "message.created"))
            .unwrap_or("unknown")
            .to_string();

        let priority = event_json
            .get("priority")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u8;

        let created_at = event_json
            .get("created_at")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

        // 事件内容：返回**完整** payload，不做任何截断。
        //
        // 原实现截断到前 200 字节，踩了两个坑：① 字节切片落在多字节字符（中文）中间会
        // panic（`byte index N is not a char boundary`），且发生在**持队列锁**期间 →
        // std Mutex 永久 poison → 消费者队列永久不可用（「发消息没响应」根因）；
        // ② 截断本身让监控页查看事件详情时信息残缺。AOP 监控是本地内存态调试视图，
        // 完整返回无顾虑，故直接返回全量 JSON。
        let payload = serde_json::to_string(&event_json).unwrap_or_default();

        Some(super::EventDetail {
            summary: super::EventSummary {
                event_id: event_id.to_string(),
                event_kind,
                order_key,
                priority,
                created_at,
                status,
            },
            payload,
        })
    }
}
#[cfg(test)]
#[path = "in_memory_tests.rs"]
mod tests;
