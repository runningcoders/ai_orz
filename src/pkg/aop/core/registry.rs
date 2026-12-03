use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use crate::pkg::logging::LogFields;
use crate::pkg::request_context::{AOP_CONTEXT_CARRIER_KEY, ContextCarrier, RequestContext};
use common::error::{Result, err};

use super::metrics_hook::{AopEventMeta, AopMetricsHook};
use super::{ConsumeMode, Consumer, Event, EventSink, Producer, RetryDecision};
use crate::pkg::aop::queue::{EventQueue, InMemoryEventQueue};
use common::enums::EventTopic;
use tracing::Level;

/// 读锁获取（poison 恢复）：std `RwLock` 在持锁任务 panic 后会**永久 poison**，
/// 之后 `.read()` / `.write()` 均返回 `Err`。在 publish / dequeue 等热路径上，这会让
/// 「事件静默不投递 / 消费队列取不到」——即用户侧的「消息无响应」。
///
/// registry 的锁只保护 `HashMap` 的 get / insert / iterate（单步、无跨步不变式），
/// poison 后取回内部 guard 继续访问是安全的，故统一恢复，而非让功能降级或 panic。
fn read_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

pub struct Registry {
    consumers: RwLock<HashMap<EventTopic, Vec<Arc<dyn Consumer>>>>,
    /// topic → 生产者索引：按 `Event::kind()` 反查归属的**唯一**依据
    ///
    /// 不变量 **1 topic : 1 producer**（`register_producer` 硬校验）—— 这正是
    /// 「按 kind 反查归属」得以成立的前提，也是 27 处 `publish` 调用点零改动的原因。
    producers_by_topic: RwLock<HashMap<EventTopic, Arc<dyn Producer>>>,
    queues: RwLock<HashMap<String, Arc<dyn EventQueue>>>,
    started: RwLock<bool>,
    /// 停机标志：异步 worker 每轮检查，true 时退出循环（优雅退出）
    shutting_down: AtomicBool,
    /// 指标采集 Hook（业务层注入，None 时零开销）
    metrics_hook: RwLock<Option<Arc<dyn AopMetricsHook>>>,
}

impl Registry {
    pub fn new() -> Self {
        Self {
            consumers: RwLock::new(HashMap::new()),
            producers_by_topic: RwLock::new(HashMap::new()),
            queues: RwLock::new(HashMap::new()),
            started: RwLock::new(false),
            shutting_down: AtomicBool::new(false),
            metrics_hook: RwLock::new(None),
        }
    }

    /// 注入指标采集 Hook（业务层在启动时调用）
    pub fn set_metrics_hook(&self, hook: Arc<dyn AopMetricsHook>) {
        let mut guard = write_lock(&self.metrics_hook);
        *guard = Some(hook);
    }

    /// 读取 hook（内部辅助方法，None 时返回 None）
    fn metrics_hook(&self) -> Option<Arc<dyn AopMetricsHook>> {
        read_lock(&self.metrics_hook).clone()
    }

    pub fn register_consumer(&self, consumer: Arc<dyn Consumer>) -> Result<()> {
        let name = consumer.name().to_string();
        let mode = consumer.consume_mode();
        let subscriptions = consumer.subscriptions();

        // 注册期硬校验：Sync 消费者内联执行、无队列无门闩，声明 ordered 是谎言。
        // 「声明了却静默不生效」比「没有这个保证」更危险（会让人据此写出依赖串行的代码），
        // 所以宁可注册失败。
        if mode == ConsumeMode::Sync && subscriptions.iter().any(|s| s.ordered) {
            return Err(err!(
                InvalidRequest,
                "sync consumer {} must not declare ordered subscription (no queue, no gate)",
                name
            ));
        }

        if mode == ConsumeMode::Async {
            let queue: Arc<dyn EventQueue> = Arc::new(InMemoryEventQueue::new());
            write_lock(&self.queues).insert(name.clone(), queue);
        }

        let mut consumers = write_lock(&self.consumers);

        for subscription in subscriptions {
            consumers
                .entry(subscription.kind)
                .or_default()
                .push(consumer.clone());
        }

        Ok(())
    }

    /// 注册生产者（装配期主动调用，**纯 push 的同步函数**）
    ///
    /// 随 `Producer::register` 的删除，它不再把 `Arc<Registry>` 反向注入生产者
    /// （发布句柄改由 `start_all` 注入的 [`EventSink`] 提供）→ 退化为一次 map 写入，
    /// 所以装配期（如 `dal::init()`）可以直接同步调用。
    ///
    /// ⚠️ 同一 `topic` 已被别的生产者占用 → **返回 Err**。若静默覆盖，另一个生产者
    /// 的事件回调会落到**错误的生产者身上**（例如 cron 的 `mark_trigger_executed`
    /// 被无关生产者接管 → 触发器永不 mark → 反复重跑）。注意 topic 枚举化防不住这条：
    /// 枚举保证「值合法」，不保证「只用一次」。
    pub fn register_producer(&self, producer: Arc<dyn Producer>) -> Result<()> {
        let topic = producer.topic();
        let name = producer.name().to_string();

        let mut producers = write_lock(&self.producers_by_topic);

        if let Some(existing) = producers.get(&topic) {
            return Err(err!(
                Conflict,
                "topic {} is already owned by producer {} — cannot register {}; 1 topic : 1 producer",
                topic,
                existing.name(),
                name
            ));
        }

        producers.insert(topic, producer);
        Ok(())
    }

    /// 按 topic 反查生产者（落空 = ①类纯通知，跳过生产者回调）
    fn producer_for(&self, kind: EventTopic) -> Option<Arc<dyn Producer>> {
        read_lock(&self.producers_by_topic).get(&kind).cloned()
    }

    /// 快照全部生产者（注册期顺序不确定 → 按 name 排序，保证启动日志稳定）
    fn producers_snapshot(&self) -> Result<Vec<Arc<dyn Producer>>> {
        let producers = read_lock(&self.producers_by_topic);

        let mut result: Vec<Arc<dyn Producer>> = producers.values().cloned().collect();
        result.sort_by(|a, b| a.name().cmp(b.name()));
        Ok(result)
    }

    pub async fn publish<E: Event>(&self, ctx: &RequestContext, event: E) {
        let kind = event.kind();

        let interested = {
            let consumers = read_lock(&self.consumers);

            consumers.get(&kind).cloned()
        };

        let Some(interested) = interested else {
            return;
        };

        // 在序列化前提取元字段
        let event_id = event.id().to_string();
        let event_kind = event.kind().as_str().to_string();
        let order_key = event.order_key().to_string();
        let priority = event.priority();
        let created_at = event.created_at();

        let mut event_json = match serde_json::to_value(event) {
            Ok(v) => v,
            Err(e) => {
                sys_error!("event serialize error: {}", e);
                return;
            }
        };

        // 统一注入元字段到 JSON 顶层，确保队列和监控能读取到一致的元数据
        if let Some(obj) = event_json.as_object_mut() {
            obj.entry("event_id")
                .or_insert(serde_json::Value::String(event_id));
            obj.entry("kind")
                .or_insert(serde_json::Value::String(event_kind));
            obj.entry("order_key")
                .or_insert(serde_json::Value::String(order_key));
            obj.entry("priority").or_insert(serde_json::json!(priority));
            obj.entry("created_at")
                .or_insert(serde_json::json!(created_at));
        }

        // 注入可传输子 context（context propagation）：抽取生产者 ctx 的可序列化
        // 标识字段随事件流转，消费侧据此重建出同源 ctx（见 carried_ctx），
        // 从而把整条链路（log_id 等）串联起来。
        if let Some(obj) = event_json.as_object_mut() {
            obj.insert(
                AOP_CONTEXT_CARRIER_KEY.to_string(),
                serde_json::to_value(ctx.to_carrier()).unwrap_or(serde_json::Value::Null),
            );
        }

        for consumer in interested {
            if !consumer.should_consume(&event_json).await {
                continue;
            }

            // 埋点：on_publish
            let meta = AopEventMeta::from_json(&event_json);
            let is_async = matches!(consumer.consume_mode(), ConsumeMode::Async);
            if let Some(hook) = self.metrics_hook() {
                hook.on_publish(consumer.name(), &meta, is_async);
            }

            match consumer.consume_mode() {
                ConsumeMode::Sync => {
                    // 同步：直接调用 on_event
                    let start = std::time::Instant::now();
                    if let Some(hook) = self.metrics_hook() {
                        hook.on_consume_start(consumer.name(), &meta);
                    }
                    let ctx = Self::carried_ctx(&event_json);
                    // 进入链路 span：将还原 ctx 的 log_id 等字段挂到当前上下文，
                    // 使消费者内部的所有日志（如 agent loop started/finished）自动携带。
                    let span = ctx.create_log_span(consumer.name(), Level::INFO);
                    let _span_guard = span.enter();
                    let outcome = match consumer.on_event(ctx, event_json.clone()).await {
                        Ok(()) => {
                            let duration_ms = start.elapsed().as_millis() as u64;
                            if let Some(hook) = self.metrics_hook() {
                                hook.on_consume_success(consumer.name(), &meta, duration_ms);
                            }
                            Ok(())
                        }
                        Err(e) => {
                            let duration_ms = start.elapsed().as_millis() as u64;
                            let err_str = format!("{:?}", e);
                            sys_error!("consumer {} sync error: {}", consumer.name(), e);
                            if let Some(hook) = self.metrics_hook() {
                                hook.on_consume_failure(
                                    consumer.name(),
                                    &meta,
                                    duration_ms,
                                    &err_str,
                                );
                            }
                            Err(err_str)
                        }
                    };
                    // Sync 内联执行、无队列 → 投递结论没有重投驱动者（`Retry` 在此无意义），
                    // 但仍经同一收尾出口：生产者回调与结论判定只有一个地方。
                    let _ = finish_consumption(self, &consumer, &meta, &event_json, outcome).await;
                }
                ConsumeMode::Async => {
                    let queue = {
                        let queues = read_lock(&self.queues);
                        queues.get(consumer.name()).cloned()
                    };

                    if let Some(queue) = queue {
                        // 门闩（同 key FIFO）是订阅者的 opt-in：只有声明了 `ordered`
                        // 的订阅才进同 key 门闩队列；未声明的直进堆（§4.1 wiring）。
                        let wants_gate = consumer
                            .subscriptions()
                            .iter()
                            .find(|s| s.kind == kind)
                            .is_none_or(|s| s.ordered);
                        let ctx = RequestContext::new_system();
                        let result = if wants_gate {
                            queue.enqueue(ctx, event_json.clone()).await
                        } else {
                            queue.enqueue_ungated(ctx, event_json.clone()).await
                        };
                        if let Err(e) = result {
                            sys_error!("consumer {} enqueue error: {}", consumer.name(), e);
                        }
                    }
                }
            }
        }
    }

    /// 该 topic 的消费链路上**是否已有**这个 event_id 在飞
    ///
    /// 「事件是否还活着」的权威判据 —— 覆盖范围包含待出队、退避重试中、正在消费
    /// 三种形态（见 `EventQueue::contains`）。
    ///
    /// ⚠️ 它是**有且仅有**的重投防重依据：数据库状态（`messages.status`）回答不了
    /// 这个问题 —— 状态可能写失败，也可能还没轮到写，队列与库的视图天然不同步。
    pub fn has_pending_event(&self, topic: EventTopic, event_id: &str) -> bool {
        // 两把锁**不同时持有**：先取 consumer 名单快照、释放 consumers 锁，再查
        // queues（避免锁顺序引发死锁；额外代价只是一次 names clone，调用频率极低）。
        let consumer_names: Vec<String> = {
            let consumers = read_lock(&self.consumers);
            match consumers.get(&topic) {
                Some(list) => list.iter().map(|c| c.name().to_string()).collect(),
                None => return false,
            }
        };

        let queues = read_lock(&self.queues);
        consumer_names
            .iter()
            .any(|name| queues.get(name).is_some_and(|q| q.contains(event_id)))
    }

    /// 从事件 JSON 还原消费侧 ctx。
    ///
    /// 提取顶层 `context_carrier` 并重建成与主 context 同源的 [`RequestContext`]
    /// （保留 log_id 等链路标识）；缺失或解析失败时回退为 system ctx。
    fn carried_ctx(event_json: &serde_json::Value) -> RequestContext {
        match ContextCarrier::from_json(event_json) {
            Some(c) => c.into_context(),
            None => {
                // 事件缺失/损坏 context_carrier：无法还原生产者链路标识，
                // 回退 new_system() 会重新生成 log_id（丢上下文）。显式告警，避免静默换号。
                sys_warn!(
                    "AOP event 缺少有效的 context_carrier，回退 new_system()（log_id 将重新生成，链路不可串联）"
                );
                RequestContext::new_system()
            }
        }
    }

    pub async fn dequeue_for(
        &self,
        consumer_name: &str,
        can_take: &(dyn for<'a> Fn(&'a serde_json::Value) -> bool + Send + Sync),
    ) -> Result<Option<serde_json::Value>> {
        let queue = {
            let queues = read_lock(&self.queues);

            queues
                .get(consumer_name)
                .ok_or_else(|| err!(NotFound, "consumer queue not found: {}", consumer_name))?
                .clone()
        };

        let ctx = RequestContext::new_system();
        let value = queue.dequeue_next_filtered(ctx, can_take).await?;
        Ok(value)
    }

    pub async fn ack(&self, consumer_name: &str, event_id: &str) -> Result<()> {
        let queue = {
            let queues = read_lock(&self.queues);

            queues
                .get(consumer_name)
                .ok_or_else(|| err!(NotFound, "consumer queue not found: {}", consumer_name))?
                .clone()
        };

        let ctx = RequestContext::new_system();
        queue.ack(ctx, event_id).await
    }

    pub async fn nack(&self, consumer_name: &str, event_id: &str) -> Result<()> {
        let queue = {
            let queues = read_lock(&self.queues);

            queues
                .get(consumer_name)
                .ok_or_else(|| err!(NotFound, "consumer queue not found: {}", consumer_name))?
                .clone()
        };

        let ctx = RequestContext::new_system();
        queue.nack(ctx, event_id).await
    }

    pub async fn start_all(self: &Arc<Self>) -> Result<()> {
        // ⚠️ 校验必须**先于**置位 `started`：本函数失败后若有人重试，`started` 已置位
        // 会直接 `return Ok(())` —— 变成「静默不启动」，比启动失败更难查。
        self.ensure_producers_for_notifying_consumers()?;

        // 原子地检查并标记 started，立即释放写锁，避免在持有锁的情况下
        // 跨 await 点（producer.start(sink).await 等）导致死锁。
        // 语义：start_all 只能成功执行一次；后续调用直接返回。
        // 失败时不回退标记——与原逻辑一致（已 spawn 的 worker 无法回收）。
        {
            let mut started = write_lock(&self.started);

            if *started {
                return Ok(());
            }
            *started = true;
        }

        // ⚠️⚠️ 恢复必须**先于** spawn workers：worker 一出队就会通过
        // `Producer::on_started` 写「已被领走」的新痕迹，而恢复的本意是清理上一世的
        // 孤儿；顺序颠倒的话，恢复会把刚写的痕迹当成孤儿冲掉（表现为「明明在跑，
        // 状态却被复位」）。
        for producer in self.producers_snapshot()? {
            if let Err(e) = producer.recover(&RequestContext::new_system()).await {
                // 恢复失败**不阻断启动**：它没有让数据变得比「孤儿状态」更糟，
                // 继续跑至少还能正常处理新事件。只留 error 日志供排障。
                sys_error!("[{}] producer recover error: {}", producer.name(), e);
            }
        }

        let async_consumers: Vec<Arc<dyn Consumer>> = {
            let consumers = read_lock(&self.consumers);

            let mut seen = std::collections::HashSet::new();
            let mut result = Vec::new();

            for consumer_list in consumers.values() {
                for consumer in consumer_list {
                    if consumer.consume_mode() == ConsumeMode::Async
                        && seen.insert(consumer.name().to_string())
                    {
                        result.push(consumer.clone());
                    }
                }
            }

            result
        };

        for consumer in async_consumers {
            let name = consumer.name().to_string();
            let concurrency = consumer.concurrency();
            let empty_sleep = consumer.empty_queue_sleep_ms();
            let error_sleep = consumer.error_retry_sleep_ms();

            let has_queue = {
                let queues = read_lock(&self.queues);
                queues.contains_key(&name)
            };

            if !has_queue {
                sys_warn!("consumer {} has no queue, skip starting workers", name);
                continue;
            }

            for worker_id in 0..concurrency {
                let consumer = consumer.clone();
                // `self: &Arc<Self>` → 直接 clone 即可：self_ref 那套「从 &self 造出
                // Arc<Self>」的绕行已随 register / 轮询段的删除一并消失。
                let registry_arc = Arc::clone(self);

                let consumer_name = name.clone();
                tokio::spawn(async move {
                    sys_info!("[{}] worker {} started", consumer_name, worker_id);
                    loop {
                        // 优雅退出：停机标志置位后，当前事件处理完即退出
                        if registry_arc.is_shutting_down() {
                            sys_info!("[{}] worker {} shutting down", consumer_name, worker_id);
                            break;
                        }
                        match registry_arc
                            .dequeue_for(&consumer_name, &|event| consumer.can_dequeue(event))
                            .await
                        {
                            Ok(Some(event_json)) => {
                                let event_id = event_json
                                    .get("event_id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("unknown")
                                    .to_string();

                                // 提取元信息 + 记录开始时间
                                let meta = AopEventMeta::from_json(&event_json);
                                let start = std::time::Instant::now();

                                // 埋点：on_consume_start
                                if let Some(hook) = registry_arc.metrics_hook() {
                                    hook.on_consume_start(&consumer_name, &meta);
                                }

                                // 生命周期起点：先把底层数据标成「已被领走」，再跑业务。
                                // 位置必须在 dequeue 之后、on_event 之前，且失败只记日志
                                // —— 状态回写失败不该丢掉这次投递（详见 Producer::on_started）。
                                if let Some(producer) =
                                    producer_for(&registry_arc, &consumer, &meta)
                                {
                                    let started_ctx = Registry::carried_ctx(&event_json);
                                    if let Err(e) =
                                        producer.on_started(&started_ctx, &event_json).await
                                    {
                                        sys_error!(
                                            "[{}] producer {} on_started error: {}",
                                            consumer_name,
                                            producer.name(),
                                            e
                                        );
                                    }
                                }

                                let ctx = Self::carried_ctx(&event_json);
                                // 进入链路 span：将还原 ctx 的 log_id 等字段挂到当前上下文，
                                // 使消费者内部的所有日志自动携带（与 HTTP 层 log_info! 同机制）。
                                let span = ctx.create_log_span(&consumer_name, Level::INFO);
                                let _span_guard = span.enter();
                                // 事件 JSON 在收尾（生产者回调）时还要用 → 传副本给消费者，
                                // 原件留给 finish_consumption（它要拿 event 喂 on_consumed）
                                let outcome = match consumer.on_event(ctx, event_json.clone()).await
                                {
                                    Ok(()) => {
                                        let duration_ms = start.elapsed().as_millis() as u64;
                                        // 埋点：on_consume_success
                                        if let Some(hook) = registry_arc.metrics_hook() {
                                            hook.on_consume_success(
                                                &consumer_name,
                                                &meta,
                                                duration_ms,
                                            );
                                        }
                                        Ok(())
                                    }
                                    Err(e) => {
                                        let duration_ms = start.elapsed().as_millis() as u64;
                                        let err_str = format!("{:?}", e);
                                        sys_error!(
                                            "[{}] on_event error for {}: {}",
                                            consumer_name,
                                            event_id,
                                            e
                                        );
                                        // 埋点：on_consume_failure
                                        if let Some(hook) = registry_arc.metrics_hook() {
                                            hook.on_consume_failure(
                                                &consumer_name,
                                                &meta,
                                                duration_ms,
                                                &err_str,
                                            );
                                        }
                                        Err(err_str)
                                    }
                                };

                                // 投递结论由 finish_consumption 单一判定：它同时触发生产者的
                                // on_consumed / on_failed，并把 RetryDecision 折算成 ack / nack。
                                // 业务收尾（如 messages 状态翻转）已在回调里完成 → 这里只落队列。
                                match finish_consumption(
                                    &registry_arc,
                                    &consumer,
                                    &meta,
                                    &event_json,
                                    outcome,
                                )
                                .await
                                {
                                    DeliveryOutcome::Ack => {
                                        // 必须调用 queue.ack 从内存队列移除事件
                                        // 否则事件永远停留在 in_progress + events，
                                        // 导致同 order_key 后续消息卡死（has_active_message 永远 true）
                                        if let Err(e) =
                                            registry_arc.ack(&consumer_name, &event_id).await
                                        {
                                            sys_error!(
                                                "[{}] queue.ack error for {}: {}",
                                                consumer_name,
                                                event_id,
                                                e
                                            );
                                        }
                                    }
                                    DeliveryOutcome::Nack => {
                                        // 必须调用 queue.nack 让事件重新入队等待重试
                                        // 否则失败事件永远停留在 in_progress，无法重试
                                        if let Err(e) =
                                            registry_arc.nack(&consumer_name, &event_id).await
                                        {
                                            sys_error!(
                                                "[{}] queue.nack error for {}: {}",
                                                consumer_name,
                                                event_id,
                                                e
                                            );
                                        }
                                        // 退避：on_event 失败后添加 sleep，避免紧密自旋
                                        // 之前 error_sleep 只用于 dequeue_for 失败，不用于 on_event 失败
                                        // 导致 Agent busy 时 nack 后立即重新入队被取出，形成 CPU 紧密自旋
                                        tokio::time::sleep(tokio::time::Duration::from_millis(
                                            error_sleep,
                                        ))
                                        .await;
                                    }
                                }
                            }
                            Ok(None) => {
                                tokio::time::sleep(tokio::time::Duration::from_millis(empty_sleep))
                                    .await;
                            }
                            Err(e) => {
                                sys_error!("[{}] dequeue error: {}", consumer_name, e);
                                tokio::time::sleep(tokio::time::Duration::from_millis(error_sleep))
                                    .await;
                            }
                        }
                    }
                });
            }

            sys_info!("[{}] started {} workers", name, concurrency);
        }

        // 逐个启动生产者：机制（自管 loop）在生产者，时机（何时 start / stop）由 AOP 统一管。
        // 框架不再代跑轮询 —— 原先那套「interval 切成 500ms 片段 + 每片自检停机标志」
        // 已收进 `ProducerLoop` 工具，由生产者用它实现自己的 loop。
        for producer in self.producers_snapshot()? {
            let name = producer.name().to_string();
            // 发布句柄预先绑定本生产者的 topic → 它发不出别人的事件
            let sink = EventSink::new(Arc::clone(self), producer.topic());

            if let Err(e) = producer.start(sink).await {
                sys_error!("[{}] start error: {}", name, e);
            }
            sys_info!("[{}] producer started (topic={})", name, producer.topic());
        }

        Ok(())
    }

    /// 启动期校验：声明了 `notify_producer` 的 topic **必须**有生产者
    ///
    /// 缺失即返回 Err（启动失败）—— 否则消费完成后无处回调，业务收尾（状态翻转 /
    /// 游标推进 / `mark_trigger_executed`）会**静默丢失**。
    /// 之所以放在这里而不是注册期：消费者与生产者的注册顺序不固定，注册期判不了。
    fn ensure_producers_for_notifying_consumers(&self) -> Result<()> {
        let consumers = read_lock(&self.consumers);
        let producers = read_lock(&self.producers_by_topic);

        let mut missing: Vec<String> = Vec::new();
        for (kind, interested) in consumers.iter() {
            let needs_callback = interested.iter().any(|c| {
                c.subscriptions()
                    .into_iter()
                    .any(|s| s.kind == *kind && s.notify_producer)
            });

            if needs_callback && !producers.contains_key(kind) {
                missing.push(kind.to_string());
            }
        }

        if missing.is_empty() {
            return Ok(());
        }

        missing.sort();
        Err(err!(
            ConfigMissing,
            "consumers declare notify_producer for {:?} but no producer is registered — 业务收尾将静默丢失",
            missing
        ))
    }

    pub fn consumer_count(&self) -> usize {
        read_lock(&self.consumers).values().map(|v| v.len()).sum()
    }

    /// 停机标志是否已置位（异步 worker 每轮检查；生产者用自己的 `ProducerLoop`）
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// 停机所有 worker 与 producer（优雅退出）
    ///
    /// 置位停机标志后，异步消费者 worker 在当前事件处理完毕后退出循环，
    /// 轮询 producer 最多在 500ms 内退出；随后逐个调用 `Producer::stop()`
    /// 停掉自管生命周期的 producer（如外部渠道 WS 监听）。
    pub async fn shutdown_all(&self) -> Result<()> {
        self.shutting_down.store(true, Ordering::SeqCst);

        // 这里就是「AOP 统一管理退出时机」：逐个 `stop()`，而 `stop()` 的契约是
        // 「置位并等 loop 真正退出」→ 返回后 loop 必已不再运行。
        for producer in self.producers_snapshot()? {
            if let Err(e) = producer.stop().await {
                sys_error!("[{}] producer stop error: {}", producer.name(), e);
            }
        }
        Ok(())
    }

    pub fn producer_count(&self) -> usize {
        read_lock(&self.producers_by_topic).len()
    }

    /// 是否存在拥有该 topic 的生产者
    ///
    /// 观测/装配自检用（与 `producer_count` 同族）。它同时是「①类纯通知」的判据：
    /// 返回 `false` 的 topic 就是「没有归属、不需要业务回调」的纯通知。
    pub fn has_producer(&self, kind: EventTopic) -> bool {
        read_lock(&self.producers_by_topic).contains_key(&kind)
    }

    pub fn queue_len(&self, consumer_name: &str) -> usize {
        read_lock(&self.queues)
            .get(consumer_name)
            .map(|q| q.len())
            .unwrap_or(0)
    }

    /// 获取所有队列的聚合统计
    pub fn all_queue_stats(&self) -> Vec<(String, crate::pkg::aop::queue::QueueStats)> {
        let queues = read_lock(&self.queues);

        let mut result = Vec::new();
        for (name, queue) in queues.iter() {
            result.push((name.clone(), queue.stats()));
        }

        // 按队列名排序
        result.sort_by(|a, b| a.0.cmp(&b.0));
        result
    }

    /// 获取指定消费者的队列统计
    pub fn queue_stats(&self, consumer_name: &str) -> Option<crate::pkg::aop::queue::QueueStats> {
        let queues = read_lock(&self.queues);
        let queue = queues.get(consumer_name)?;
        Some(queue.stats())
    }

    /// 查询指定消费者队列中的事件
    pub fn query_events(
        &self,
        consumer_name: &str,
        filter: crate::pkg::aop::queue::EventQueryFilter,
    ) -> Option<Vec<crate::pkg::aop::queue::EventSummary>> {
        let queues = read_lock(&self.queues);
        let queue = queues.get(consumer_name)?;
        Some(queue.query_events(filter))
    }

    /// 获取指定消费者队列中的事件详情
    pub fn get_event(
        &self,
        consumer_name: &str,
        event_id: &str,
    ) -> Option<crate::pkg::aop::queue::EventDetail> {
        let queues = read_lock(&self.queues);
        let queue = queues.get(consumer_name)?;
        queue.get_event(event_id)
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

/// `on_event` 的投递结论（由 [`finish_consumption`] 判定，调用方负责落到队列上）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveryOutcome {
    /// 消费成功 → 队列 `ack`，事件移除
    Ack,
    /// 消费失败 → 队列 `nack`，按既有退避重投
    Nack,
}

/// 消费收尾 —— Sync 内联路径与 Async worker 路径的**唯一**收尾出口
///
/// 单一出口的意义：投递结论只在一个地方判定，避免「又长出两条路径」。它同时负责
/// 两件事：**触发生产者业务回调** + **给出投递结论**（调用方只管把结论落到队列上）。
///
/// 归属职责分工（三条不变量，均已写进实现）：
/// 1. **终局判定归消费者**：`Err` 后先问 `Consumer::decide_retry` —— 无论有没有生产者。
///    （旧版由 `Producer::on_failed` 的返回值决定，于是「没有生产者的 topic」就
///    退化成无限重投，还得为每个 topic 造一个只为兜次数的生产者。）
/// 2. **状态变更归生产者**：结论传给 `Producer::on_failed`，它据此更新底层数据；
///    `Discard` 时再回调一次 `on_consumed`（游标型生产者靠它跨过坏条目）。
/// 3. **业务回调先于 `queue.ack`**，且**回调自身失败不改变投递结论**
///    （错误只记日志：业务收尾是生产者的责任，不能靠「卡住队列」来重试）。
async fn finish_consumption(
    registry: &Registry,
    consumer: &Arc<dyn Consumer>,
    meta: &AopEventMeta,
    event_json: &serde_json::Value,
    outcome: std::result::Result<(), String>,
) -> DeliveryOutcome {
    match outcome {
        Ok(()) => {
            if let Some(producer) = producer_for(registry, consumer, meta) {
                // 回调需要一份 ctx：worker 里 `on_event(ctx, ..)` 是按值 move，到此 ctx 已被移走
                // → 从封套还原同源 ctx（顺带修掉 P4：业务收尾不再跑在断链的 `new_system()` 上）
                let ctx = Registry::carried_ctx(event_json);
                callback_consumed(&*producer, &ctx, event_json, consumer).await;
            }
            DeliveryOutcome::Ack
        }
        Err(err) => finish_failure(registry, consumer, meta, event_json, &err).await,
    }
}

/// 失败分支：先由**消费者**定终局，再把它交给生产者做数据收尾
async fn finish_failure(
    registry: &Registry,
    consumer: &Arc<dyn Consumer>,
    meta: &AopEventMeta,
    event_json: &serde_json::Value,
    err: &str,
) -> DeliveryOutcome {
    // ⚠️ 先问消费者，且**与有无生产者无关** —— 判定权不属于生产者。
    let decision = consumer.decide_retry(err, meta.attempt);

    let Some(producer) = producer_for(registry, consumer, meta) else {
        // 没有生产者 = 没有底层数据要收尾；消费者给出的结论照常落到队列上
        return delivery_of(decision, registry, consumer, meta, event_json, err).await;
    };

    // 回调需要一份 ctx：worker 里 `on_event(ctx, ..)` 是按值 move，到此 ctx 已被移走
    // → 从封套还原同源 ctx（顺带修掉 P4：业务收尾不再跑在断链的 `new_system()` 上）
    let ctx = Registry::carried_ctx(event_json);
    if let Err(e) = producer
        .on_failed(&ctx, event_json, err, decision, meta.attempt)
        .await
    {
        // 收尾写失败 ≠ 判定失败：结论仍按消费者的判断走，这里只留日志
        // （数据层面的不一致由启动恢复兜底，例如 messages 仍为 Pending 会被重投）
        sys_error!(
            "[{}] producer {} on_failed error (decision={:?} unchanged): {}",
            consumer.name(),
            producer.name(),
            decision,
            e
        );
    }

    delivery_of(decision, registry, consumer, meta, event_json, err).await
}

/// 把终局判定落到队列结论上；`Discard` 顺便完成日志 / 埋点 / `on_consumed` 收尾
async fn delivery_of(
    decision: RetryDecision,
    registry: &Registry,
    consumer: &Arc<dyn Consumer>,
    meta: &AopEventMeta,
    event_json: &serde_json::Value,
    err: &str,
) -> DeliveryOutcome {
    match decision {
        RetryDecision::Retry => DeliveryOutcome::Nack,
        RetryDecision::Discard => {
            // 本设计里**唯一不可逆**的动作：事件永久移除且无死信存储
            // → 必须留下 error 日志与独立埋点（不得混入失败率，见 on_consume_discarded）
            sys_error!(
                "event DISCARDED: consumer={} event_id={} attempt={} err={}",
                consumer.name(),
                meta.event_id,
                meta.attempt,
                err
            );
            if let Some(hook) = registry.metrics_hook() {
                hook.on_consume_discarded(consumer.name(), meta, err);
            }

            // ⚠️ Discard 后**仍要**回调 on_consumed：否则游标型生产者
            // （如 IMAP 游标）跨不过这条坏事件，下轮会重新拉到同一封，形成死循环。
            if let Some(producer) = producer_for(registry, consumer, meta) {
                let ctx = Registry::carried_ctx(event_json);
                callback_consumed(&*producer, &ctx, event_json, consumer).await;
            }
            DeliveryOutcome::Ack
        }
    }
}

/// 反查本次消费该通知的生产者
///
/// 归属靠 kind → producer 索引反查，**不需要**在消费者里再写一遍 `if kind != ..` 判断：
/// ①事件封套的 `kind` 必须解析成已知 topic；②该消费者**对本 kind 显式声明了
/// `notify_producer`**。两条都满足才回调。
fn producer_for(
    registry: &Registry,
    consumer: &Arc<dyn Consumer>,
    meta: &AopEventMeta,
) -> Option<Arc<dyn Producer>> {
    EventTopic::parse(&meta.event_kind)
        .filter(|kind| declares_notify_producer(consumer, *kind))
        .and_then(|kind| registry.producer_for(kind))
}

/// 该消费者是否对某 topic 显式声明了 `notify_producer`
///
/// 归属靠 kind → producer 索引反查，**不需要**在消费者里再写一遍 `if kind != ..` 判断。
fn declares_notify_producer(consumer: &Arc<dyn Consumer>, kind: EventTopic) -> bool {
    consumer
        .subscriptions()
        .into_iter()
        .any(|s| s.kind == kind && s.notify_producer)
}

/// 触发生产者的业务收尾；失败只记日志，**不改变投递结论**
async fn callback_consumed(
    producer: &dyn Producer,
    ctx: &RequestContext,
    event_json: &serde_json::Value,
    consumer: &Arc<dyn Consumer>,
) {
    if let Err(e) = producer.on_consumed(ctx, event_json).await {
        sys_error!(
            "[{}] producer {} on_consumed error: {}",
            consumer.name(),
            producer.name(),
            e
        );
    }
}
#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
