//! Message DAL 模块
//!
//! 基础消息数据访问层，提供消息保存和查询能力
//! 所有保存的消息都会自动发布到 AOP 事件中心

use crate::models::events::MessageCreatedEvent;
use crate::models::message::{Message, MessagePo};
use crate::models::vector::{VectorIndexParams, Vectorizable};
use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::aop::{self, Producer, RetryDecision};
use crate::pkg::background_task::TaskProgressCounter;
use crate::service::dao::cortex::CortexDao;
use crate::service::dao::message::{
    self, MessageDao, MessageQuery, MessageSearch, MessageVectorDao,
};
use crate::service::dao::model_provider::ModelProviderDao;
use crate::service::dao::organization::OrganizationDao;
use common::enums::VectorRebuildMode;
use common::enums::{EventTopic, MessageRole, MessageStatus, MessageType};
use common::error::Result;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

static MESSAGE_DAL: OnceLock<Arc<dyn MessageDal>> = OnceLock::new();

pub fn dal() -> Arc<dyn MessageDal> {
    MESSAGE_DAL.get().cloned().unwrap()
}

/// 装配消息 DAL 单例，并把它**同时**注册为 `message.created` 的生产者
///
/// 同一个对象、两种身份（`Arc<MessageDalImpl>` 各 coerce 一次）：
/// - `Arc<dyn MessageDal>`：业务读写的入口；
/// - `Arc<dyn Producer>`：`message.created` 的**归属** —— 消费完成后由它做业务收尾
///   （`messages.status` 翻转），即原先写在 `consumer/message.rs` 里的 `ack` / `nack`。
///
/// ⚠️ 必须在 `aop::init_all()`（即 `start_all`）**之前**调用：`start_all` 会校验
/// 「声明了 `notify_producer` 的 topic 必须有生产者」，缺了它启动即失败。
/// 实际启动顺序已满足：`service::init()` → `dal::init_all()` 早于 `aop::init_all()`。
pub fn init() {
    let dal = new_impl(
        message::dao(),
        message::vector_dao(),
        crate::service::dao::cortex::dao(),
        crate::service::dao::model_provider::dao(),
        crate::service::dao::organization::dao(),
    );

    // 幂等：OnceLock 抢占失败 = 已初始化过（生产只调一次；测试里
    // `init_service_for_test()` 会被反复调用）→ 直接返回，避免第二次
    // `register_producer` 撞上 topic 占用校验
    // 同一个底层分配，两次 coerce：先取强类型副本，再各自转 trait object
    let concrete = Arc::clone(&dal);
    let as_dal: Arc<dyn MessageDal> = concrete;
    if MESSAGE_DAL.set(as_dal).is_err() {
        return;
    }

    let as_producer: Arc<dyn Producer> = dal;
    aop::registry()
        .register_producer(as_producer)
        .expect("register message.created producer (topic 占用冲突 = 装配错误)");
}

/// 构造具体的 `MessageDalImpl`
///
/// 存在的理由：注册生产者需要**具体类型的** `Arc<MessageDalImpl>`（才能各自 coerce
/// 成 `Arc<dyn MessageDal>` 与 `Arc<dyn Producer>`）；而 [`new`] 的返回类型
/// `Arc<dyn MessageDal>` 保持不动（测试在用）。
pub(crate) fn new_impl(
    message_dao: Arc<dyn MessageDao + Send + Sync>,
    message_vector_dao: Arc<dyn MessageVectorDao + Send + Sync>,
    cortex_dao: Arc<dyn CortexDao + Send + Sync>,
    model_provider_dao: Arc<dyn ModelProviderDao + Send + Sync>,
    organization_dao: Arc<dyn OrganizationDao + Send + Sync>,
) -> Arc<MessageDalImpl> {
    Arc::new(MessageDalImpl {
        message_dao,
        message_vector_dao,
        cortex_dao,
        model_provider_dao,
        organization_dao,
    })
}

pub fn new(
    message_dao: Arc<dyn MessageDao + Send + Sync>,
    message_vector_dao: Arc<dyn MessageVectorDao + Send + Sync>,
    cortex_dao: Arc<dyn CortexDao + Send + Sync>,
    model_provider_dao: Arc<dyn ModelProviderDao + Send + Sync>,
    organization_dao: Arc<dyn OrganizationDao + Send + Sync>,
) -> Arc<dyn MessageDal> {
    new_impl(
        message_dao,
        message_vector_dao,
        cortex_dao,
        model_provider_dao,
        organization_dao,
    )
}

#[async_trait::async_trait]
pub trait MessageDal: Send + Sync {
    async fn save_message(&self, ctx: RequestContext, message: &Message) -> Result<()>;

    async fn query(&self, ctx: RequestContext, query: MessageQuery) -> Result<Vec<Message>>;

    async fn list_by_task_id(
        &self,
        ctx: RequestContext,
        task_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Message>>;

    async fn list_by_project_id(
        &self,
        ctx: RequestContext,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Message>>;

    async fn list_by_from_id(
        &self,
        ctx: RequestContext,
        from_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Message>>;

    async fn list_by_to_id(
        &self,
        ctx: RequestContext,
        to_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Message>>;

    async fn list_by_status(
        &self,
        ctx: RequestContext,
        status: Vec<MessageStatus>,
        limit: Option<usize>,
    ) -> Result<Vec<Message>>;

    async fn update_status(
        &self,
        ctx: RequestContext,
        message_id: &str,
        status: MessageStatus,
    ) -> Result<()>;

    /// 按 ID 集合批量更新状态（透传 DAO 单条 `IN (...)` SQL，返回影响行数）
    async fn update_status_batch(
        &self,
        ctx: RequestContext,
        message_ids: &[String],
        status: MessageStatus,
    ) -> Result<u64>;

    async fn count_by_task_id(&self, ctx: RequestContext, task_id: &str) -> Result<u64>;

    /// 统计符合查询条件的消息数量（透传 DAO count）
    async fn count(&self, ctx: RequestContext, query: MessageQuery) -> Result<u64>;

    async fn find_by_id(&self, ctx: RequestContext, id: &str) -> Result<Option<Message>>;

    /// 按 ID 读取消息，**不过滤撤回态**（`Recalled` 也能读到）
    ///
    /// [`Self::find_by_id`] 继承了 `MessageQuery` 的软删除默认过滤（`status != 0`，
    /// 见 `dao/message/sqlite.rs::push_query_filters`），撤回态对业务读路径不可见 —— 这是
    /// 「撤回=逻辑作废」的正常语义。但两条链路必须能看见撤回态：
    /// - **撤回幂等校验**：已撤回的消息要回 `already_recalled` 而不是 404；
    /// - **消费入口守卫**：撤回的消息事件仍在 AOP 队列里，出队时 `find_by_id` 返回
    ///   `None`，若把它当「消息不存在」上抛，框架会 nack 重投 8 次 —— 撤回反而把该
    ///   Agent 的队列堵死（与撤回的初衷完全相反）。
    async fn find_by_id_with_recalled(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<Message>>;

    /// 按外部渠道键反查内部消息 ID（未留痕返回 None）
    ///
    /// 入站幂等吸收用：external_key 已存在 → 该外部消息已落库（游标回退 / 服务端
    /// 重推 / 事件重投后的重复拉取），跳过落库返回既有消息，避免重复投递给 Agent。
    async fn find_id_by_external_key(
        &self,
        ctx: RequestContext,
        external_key: &str,
    ) -> Result<Option<String>>;

    /// 按外部渠道键 + 接收者（`to_id`）反查内部消息 ID（未留痕返回 None）
    ///
    /// 同一外部消息按接收者各落一份副本（`external_key` 相同、`to_id` 不同），
    /// 入站幂等去重与消息链反查都需要带接收者维度，避免多个接收者互相吞消息。
    async fn find_id_by_external_key_for_recipient(
        &self,
        ctx: RequestContext,
        external_key: &str,
        to_id: &str,
    ) -> Result<Option<String>>;

    /// 检查指定任务是否已有「未完成」的指定类型消息（`Pending` 或 `Processing`）
    ///
    /// ⚠️ 必须用 `unfinished` 而非 `pending`（见 [`common::enums::MessageStatus::is_unfinished`]）：
    /// 消息一旦被消费侧领走就写成 `Processing`，若这里只认 `Pending`，正在处理的那条
    /// 会「隐形」—— 同一个任务会被重复派发。
    ///
    /// 用于 `dispatch_ready_successors` 补发前对**该任务**去重（不是按 Agent）：
    /// 同一 Agent 可能同时挂着多条不同任务的指派，按 Agent 去重会误判并饿死任务。
    async fn has_unfinished_message_for_task(
        &self,
        ctx: RequestContext,
        task_id: &str,
        message_type: MessageType,
    ) -> Result<bool>;

    /// 重新发布 `message.created` 事件，唤醒该消息的接收方（滞留 Pending 的兜底重投）
    ///
    /// 与 [`Self::save_message`] 共用同一个事件构造点 —— 重投的是**同一条消息**，
    /// 不是新消息。两道安全保障：
    /// 1. **队列可见性**（主）：先问 `has_pending_event`，队列里已有就不再发布；
    /// 2. **消费侧幂等**（辅）：即便撞车，`consumer/message.rs::handle_message`
    ///    见到 `status == Processed` 直接跳过。
    ///
    /// 返回 [`RepublishOutcome`] 而非 bool —— 「没发布」有两种截然不同的含义，
    /// 压成一个 `false` 会让调用方日志分不清「它没丢」和「它不该被救」。
    async fn republish_created(
        &self,
        ctx: RequestContext,
        message_id: &str,
    ) -> Result<RepublishOutcome>;

    async fn delete_message(&self, ctx: RequestContext, id: &str) -> Result<()>;

    async fn delete_by_task_id(&self, ctx: RequestContext, task_id: &str) -> Result<()>;

    async fn search(&self, ctx: RequestContext, search: MessageSearch) -> Result<Vec<Message>>;

    /// 🔄 重建所有消息的向量索引
    ///
    /// 无条件清空向量集合后，**分页**查询全量消息，逐条重新生成 embedding 并 upsert。
    /// 单条失败不影响整体，用 log_warn! 记录；每页处理完通过 `progress` 上报条数。
    async fn rebuild_vectors(
        &self,
        ctx: RequestContext,
        progress: &crate::pkg::background_task::TaskProgressCounter,
        mode: VectorRebuildMode,
    ) -> Result<()>;
}

/// [`MessageDal::republish_created`] 的结论
///
/// 三种情况必须分开：**「没丢」与「不该救」在运维视角完全是两回事**，压成一个
/// `false` 会让「重投 0 条」这条日志无法判断到底该不该紧张。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepublishOutcome {
    /// 已重新发布事件（队列里原本没有它 ⇒ 它确实掉队了）
    Redelivered,
    /// 队列里已有同一条事件 ⇒ 它没丢，只是还没轮到 / 正在跑；本次未发布任何东西
    AlreadyQueued,
    /// 消息不该重投：不存在、已撤回、或已不是待处理状态
    NotPending,
}

pub(crate) struct MessageDalImpl {
    message_dao: Arc<dyn MessageDao>,
    message_vector_dao: Arc<dyn MessageVectorDao>,
    cortex_dao: Arc<dyn CortexDao>,
    model_provider_dao: Arc<dyn ModelProviderDao>,
    organization_dao: Arc<dyn OrganizationDao>,
}

#[async_trait::async_trait]
impl MessageDal for MessageDalImpl {
    async fn save_message(&self, ctx: RequestContext, message: &Message) -> Result<()> {
        self.message_dao.insert(ctx.clone(), &message.po).await?;

        // 反射模式 = 实时对话：直接投递到该 Agent 的会话队列，不走强消息队列。
        // ⚠️ 状态保持 Pending —— 等旁路真正把消息拉进循环时才翻 Processed
        // （`handle_guidance` / `ReflexInbox::drain`）。没被消费的消息会保持 Pending，
        // 由补投生产者重新发布，交给消费者分路器兜底（仍在反射就改道，否则正常唤醒）。
        if !try_deliver_to_reflex(&ctx, message).await {
            publish_message_created(&ctx, message).await;
        }

        // 组织级开关：默认不构建消息向量索引（enable_message_vector 默认 false）。
        // 配置经组织 DAO 的缓存读取；关闭时连 Embedding Provider 都不查，
        // 关键词 FTS 搜索不受影响。
        let vector_enabled = match message.po.organization_id.as_deref() {
            Some(org_id) => self
                .organization_dao
                .get_org_config(ctx.clone(), org_id)
                .await
                .map(|config| config.enable_message_vector)
                .unwrap_or(false),
            None => false,
        };
        if !vector_enabled {
            log_debug!(
                &ctx,
                "vector_index",
                message_id = %message.po.id,
                "组织未开启消息向量索引，跳过"
            );
            return Ok(());
        }

        match try_build_vector_params_for_entity(
            ctx.clone(),
            &*self.cortex_dao,
            &*self.model_provider_dao,
            &message.po,
        )
        .await
        {
            Ok(Some(vec_params)) => {
                if let Err(e) = self
                    .message_vector_dao
                    .upsert_vector(ctx.clone(), &message.po.id, &vec_params)
                    .await
                {
                    log_warn!(
                        &ctx,
                        "vector_index",
                        message_id = %message.po.id,
                        error = ?e,
                        "消息向量索引写入失败，已降级"
                    );
                }
            }
            Ok(None) => {
                log_debug!(
                    &ctx,
                    "vector_index",
                    message_id = %message.po.id,
                    "无可用 Embedding Provider，跳过向量索引"
                );
            }
            Err(e) => {
                log_warn!(
                    &ctx,
                    "vector_index",
                    message_id = %message.po.id,
                    error = ?e,
                    "消息向量化失败，已降级"
                );
            }
        }

        Ok(())
    }

    async fn query(&self, ctx: RequestContext, query: MessageQuery) -> Result<Vec<Message>> {
        let pos = self.message_dao.query(ctx, query).await?;
        Ok(pos.into_iter().map(Message::from_po).collect())
    }

    async fn list_by_task_id(
        &self,
        ctx: RequestContext,
        task_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Message>> {
        self.query(
            ctx,
            MessageQuery {
                task_id: Some(task_id.to_string()),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn list_by_project_id(
        &self,
        ctx: RequestContext,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Message>> {
        self.query(
            ctx,
            MessageQuery {
                project_id: Some(project_id.to_string()),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn list_by_from_id(
        &self,
        ctx: RequestContext,
        from_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Message>> {
        self.query(
            ctx,
            MessageQuery {
                from_id: Some(from_id.to_string()),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn list_by_to_id(
        &self,
        ctx: RequestContext,
        to_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Message>> {
        self.query(
            ctx,
            MessageQuery {
                to_id: Some(to_id.to_string()),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn list_by_status(
        &self,
        ctx: RequestContext,
        status: Vec<MessageStatus>,
        limit: Option<usize>,
    ) -> Result<Vec<Message>> {
        self.query(
            ctx,
            MessageQuery {
                status_in: Some(status),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn update_status(
        &self,
        ctx: RequestContext,
        message_id: &str,
        status: MessageStatus,
    ) -> Result<()> {
        self.message_dao
            .update_status(ctx, message_id, status)
            .await
    }

    async fn update_status_batch(
        &self,
        ctx: RequestContext,
        message_ids: &[String],
        status: MessageStatus,
    ) -> Result<u64> {
        self.message_dao
            .update_status_batch(ctx, message_ids, status)
            .await
    }

    async fn count_by_task_id(&self, ctx: RequestContext, task_id: &str) -> Result<u64> {
        // 语法糖：调用通用 count
        self.count(
            ctx,
            MessageQuery {
                task_id: Some(task_id.to_string()),
                ..Default::default()
            },
        )
        .await
    }

    async fn count(&self, ctx: RequestContext, query: MessageQuery) -> Result<u64> {
        self.message_dao.count(ctx, query).await
    }

    async fn find_by_id(&self, ctx: RequestContext, id: &str) -> Result<Option<Message>> {
        let opt = self.message_dao.find_by_id(ctx, id).await?;
        Ok(opt.map(Message::from_po))
    }

    /// 见 trait 文档：显式给出全部状态，**绕过** `status != 0` 的软删除默认过滤
    async fn find_by_id_with_recalled(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<Message>> {
        let rows = self
            .message_dao
            .query(
                ctx,
                MessageQuery {
                    id: Some(id.to_string()),
                    // 显式列出全部状态 ⇒ push_query_filters 不再叠加 `status != 0`
                    status_in: Some(vec![
                        MessageStatus::Recalled,
                        MessageStatus::Pending,
                        MessageStatus::Processing,
                        MessageStatus::Processed,
                        MessageStatus::Failed,
                        MessageStatus::Cancelled,
                    ]),
                    limit: Some(1),
                    ..Default::default()
                },
            )
            .await?;
        Ok(rows.into_iter().next().map(Message::from_po))
    }

    async fn find_id_by_external_key(
        &self,
        ctx: RequestContext,
        external_key: &str,
    ) -> Result<Option<String>> {
        self.message_dao
            .find_id_by_external_key(ctx, external_key)
            .await
    }

    async fn find_id_by_external_key_for_recipient(
        &self,
        ctx: RequestContext,
        external_key: &str,
        to_id: &str,
    ) -> Result<Option<String>> {
        self.message_dao
            .find_id_by_external_key_for_recipient(ctx, external_key, to_id)
            .await
    }

    async fn has_unfinished_message_for_task(
        &self,
        ctx: RequestContext,
        task_id: &str,
        message_type: MessageType,
    ) -> Result<bool> {
        let count = self
            .count(
                ctx,
                MessageQuery {
                    task_id: Some(task_id.to_string()),
                    message_type: Some(message_type),
                    // 宽口径：已派发（`Processing`）也算「这条还在处理」，不能重复投递
                    status_in: Some(vec![MessageStatus::Pending, MessageStatus::Processing]),
                    ..Default::default()
                },
            )
            .await?;
        Ok(count > 0)
    }

    async fn republish_created(
        &self,
        ctx: RequestContext,
        message_id: &str,
    ) -> Result<RepublishOutcome> {
        let Some(po) = self.message_dao.find_by_id(ctx.clone(), message_id).await? else {
            return Ok(RepublishOutcome::NotPending);
        };
        // ① 状态判据（窄）：只有 `Pending` 是「没人领走」，`Processing` 说明消费侧
        //    已领走 —— 尽管此时队列里必有它的事件，仍先按状态挡一道，省一次查队列。
        //    `Recalled` 被软删除过滤挡在 `find_by_id` 外面（这里依赖它，不再重复判）。
        if po.status != MessageStatus::Pending {
            return Ok(RepublishOutcome::NotPending);
        }

        // ② 队列可见性（主判据）：这是「事件有没有丢」的真相。
        //    幂等键是 event_id，而 `MessageCreatedEvent::id()` 返回的就是 message_id
        //    —— 有 `MessageCreatedEvent` 的单测盯住这个不变量，别把它改成 uuid。
        if aop::registry().has_pending_event(EventTopic::MessageCreated, &po.id) {
            return Ok(RepublishOutcome::AlreadyQueued);
        }

        publish_message_created(&ctx, &Message::from_po(po)).await;
        Ok(RepublishOutcome::Redelivered)
    }

    async fn delete_message(&self, ctx: RequestContext, id: &str) -> Result<()> {
        self.message_dao.delete(ctx.clone(), id).await?;
        if let Err(e) = self.message_vector_dao.delete_vector(ctx.clone(), id).await {
            log_warn!(
                &ctx,
                "vector_index",
                message_id = %id,
                error = ?e,
                "消息向量索引删除失败，已降级"
            );
        }
        Ok(())
    }

    async fn delete_by_task_id(&self, ctx: RequestContext, task_id: &str) -> Result<()> {
        let ctx = ctx.to_builder().task_id(task_id).build();
        self.message_dao.delete_by_task_id(ctx, task_id).await
    }

    async fn search(&self, ctx: RequestContext, mut search: MessageSearch) -> Result<Vec<Message>> {
        // 如果有关键词但还没有 query_vector，尝试嵌入关键词生成查询向量
        if let Some(keyword) = &search.keyword
            && search.query_vector.is_none()
            && let Some(provider) = self
                .model_provider_dao
                .get_default_embedding_provider(ctx.clone())
                .await?
        {
            match self
                .cortex_dao
                .embed_text_for_search(ctx.clone(), &provider, keyword)
                .await
            {
                Ok(params) => {
                    search.query_vector = Some(params.vector);
                }
                Err(e) => {
                    log_warn!(
                        ctx.clone(),
                        "vector_search",
                        "Message keyword embedding failed: {}, fallback to keyword only",
                        e
                    );
                }
            }
        }

        let (keyword_matches, vector_matches) = do_search(
            &*self.message_dao,
            &*self.message_vector_dao,
            ctx.clone(),
            &search,
        )
        .await?;

        let merged = merge_search_results(keyword_matches, vector_matches, &search);

        Ok(merged)
    }

    async fn rebuild_vectors(
        &self,
        ctx: RequestContext,
        progress: &TaskProgressCounter,
        _mode: VectorRebuildMode,
    ) -> Result<()> {
        // 清空全部 message 向量：天然让“关闭开关的 org”无残留（已被清、不重建）
        self.message_vector_dao
            .clear_collection(ctx.clone())
            .await?;

        // 分页重建：默认排序 `created_at ASC`（不可变）翻页，排序键稳定 ⇒ 不会漏行。
        // 期间新写入的消息会由常规写路径自行 upsert 向量，故偏移漂移无副作用。
        // 组织级开关逐条读取（DAO 读穿缓存，同组织仅首次落库）。
        let mut enabled = 0usize;
        let mut skipped = 0usize;
        let mut offset = 0usize;
        loop {
            let page = self
                .query(
                    ctx.clone(),
                    MessageQuery {
                        limit: Some(crate::service::dal::VECTOR_REBUILD_PAGE_SIZE),
                        offset: Some(offset),
                        ..Default::default()
                    },
                )
                .await?;
            let fetched = page.len();
            if fetched == 0 {
                break;
            }

            for message in page {
                let org_id = message.po.organization_id.clone().unwrap_or_default();
                // 无组织归属的消息不建向量
                if org_id.is_empty() {
                    skipped += 1;
                    continue;
                }
                // DAL→DAO 注入字段读取组织级开关，关闭则整组跳过
                let cfg = self
                    .organization_dao
                    .get_org_config(ctx.clone(), &org_id)
                    .await?;
                if !cfg.enable_message_vector {
                    skipped += 1;
                    continue;
                }
                enabled += 1;
                let ctx = enrich_ctx(&ctx, &message.po);
                match try_build_vector_params_for_entity(
                    ctx.clone(),
                    &*self.cortex_dao,
                    &*self.model_provider_dao,
                    &message.po,
                )
                .await
                {
                    Ok(Some(vec_params)) => {
                        if let Err(e) = self
                            .message_vector_dao
                            .upsert_vector(ctx.clone(), message.id(), &vec_params)
                            .await
                        {
                            log_warn!(
                                &ctx,
                                "vector_index",
                                message_id = %message.id(),
                                error = ?e,
                                "消息向量索引重建失败，已降级"
                            );
                        }
                    }
                    Err(e) => {
                        log_warn!(
                            &ctx,
                            "vector_index",
                            message_id = %message.id(),
                            error = ?e,
                            "消息向量化失败，已降级"
                        );
                    }
                    _ => {}
                }
            }

            offset += fetched;
            progress.advance(fetched);
            if fetched < crate::service::dal::VECTOR_REBUILD_PAGE_SIZE {
                break;
            }
        }

        sys_info!(
            &ctx,
            "vector_index",
            "rebuild message vectors: enabled_msgs={} skipped_msgs={}",
            enabled,
            skipped
        );
        Ok(())
    }
}

async fn try_build_vector_params_for_entity(
    ctx: RequestContext,
    cortex_dao: &dyn CortexDao,
    model_provider_dao: &dyn ModelProviderDao,
    entity: &dyn Vectorizable,
) -> Result<Option<VectorIndexParams>> {
    let Some(provider) = model_provider_dao
        .get_default_embedding_provider(ctx.clone())
        .await?
    else {
        return Ok(None);
    };

    let params = cortex_dao.embed_entity(ctx, &provider, entity).await?;
    Ok(Some(params))
}

async fn do_search(
    message_dao: &dyn MessageDao,
    message_vector_dao: &dyn MessageVectorDao,
    ctx: RequestContext,
    search: &MessageSearch,
) -> Result<(Vec<Message>, Vec<Message>)> {
    use crate::models::vector::{MatchType, SearchMatchInfo};

    let keyword_matches = if search.keyword.is_some() {
        let results = message_dao
            .search_messages(ctx.clone(), search.clone())
            .await?;
        results
            .into_iter()
            .map(|(po, fts_rank)| {
                let mut msg = Message::from_po(po);
                msg.search_match = Some(SearchMatchInfo {
                    match_type: MatchType::Keyword,
                    fts_rank,
                    ..Default::default()
                });
                msg
            })
            .collect()
    } else {
        Vec::new()
    };

    let vector_matches = if let Some(query_vector) = &search.query_vector {
        // pre-filter：白名单字段（organization_id / task_id / project_id / from_id /
        // to_id / status_in）在 DAO 内转译为向量谓词下推，Top-K 在满足谓词的候选集内选取
        let results = message_vector_dao
            .search_vector(
                ctx.clone(),
                query_vector,
                search.top_k.unwrap_or(20),
                &search.filters,
            )
            .await?;

        // ⚠️ 非白名单字段（reply_to_id / root_id / to_role / message_type 等）仍需
        // 回业务表过滤兜底；白名单字段在此重复校验，双保险不损害正确性。
        let hit_ids: Vec<String> = results.iter().map(|h| h.row.id.clone()).collect();
        let mut hits_by_id: HashMap<String, MessagePo> = HashMap::new();
        if !hit_ids.is_empty() {
            let lookup = MessageQuery {
                ids: Some(hit_ids),
                // 按 id 精确回填，不能被调用方 limit / offset 截断（最终条数由合并阶段收口）
                limit: None,
                offset: None,
                order_by: None,
                ..search.filters.clone()
            };
            for po in message_dao.query(ctx.clone(), lookup).await? {
                hits_by_id.insert(po.id.clone(), po);
            }
        }

        // 按向量距离顺序保留命中集（去重与融合排序在 merge_search_results 中完成）
        let mut matches = Vec::new();
        for hit in results {
            if let Some(po) = hits_by_id.remove(&hit.row.id) {
                let mut msg = Message::from_po(po);
                msg.search_match = Some(SearchMatchInfo {
                    match_type: MatchType::Vector,
                    vector_distance: Some(hit.distance),
                    embedding_model: Some(hit.row.meta.embedding_model.clone()),
                    content_hash: Some(hit.row.meta.content_hash.clone()),
                    indexed_at: Some(hit.row.meta.indexed_at),
                    ..Default::default()
                });
                matches.push(msg);
            }
        }
        matches
    } else {
        Vec::new()
    };

    Ok((keyword_matches, vector_matches))
}

fn merge_search_results(
    keyword_matches: Vec<Message>,
    vector_matches: Vec<Message>,
    search: &MessageSearch,
) -> Vec<Message> {
    use crate::models::vector::{MatchType, sort_by_relevance};
    use std::collections::HashMap;

    // 合并去重：关键词命中作为基底（自带 fts_rank），向量命中补充距离并升级 Hybrid。
    // 打分与排序统一交给 `sort_by_relevance`：语义 + 关键词加权相加，双路命中叠加。
    let mut merged: Vec<Message> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    for msg in keyword_matches {
        let id = msg.id().to_string();
        if let std::collections::hash_map::Entry::Vacant(e) = seen.entry(id) {
            e.insert(merged.len());
            merged.push(msg);
        }
    }

    for msg in vector_matches {
        let id = msg.id().to_string();
        if let Some(&idx) = seen.get(&id) {
            let existing = &mut merged[idx];
            if let Some(match_info) = existing.search_match.as_mut() {
                match_info.match_type = MatchType::Hybrid;
                if let Some(distance) = msg.search_match.as_ref().and_then(|m| m.vector_distance) {
                    match_info.vector_distance = Some(distance);
                }
            }
        } else {
            seen.insert(id, merged.len());
            merged.push(msg);
        }
    }

    sort_by_relevance(&mut merged, |m| m.search_match.as_ref());

    let limit = search.filters.limit.unwrap_or(20);
    merged.into_iter().take(limit).collect()
}

fn enrich_ctx(ctx: &RequestContext, po: &MessagePo) -> RequestContext {
    ctx.to_builder()
        .try_project_id(po.project_id.as_deref())
        .try_task_id(po.task_id.as_deref())
        .build()
}

impl MessageDalImpl {
    /// 事件封套里的 `event_id` 就是 messages 表主键
    ///
    /// `MessageCreatedEvent::id()` 返回的正是 message_id，而 `Registry::publish` 会把
    /// `event.id()` 注入封套顶层的 `event_id` —— 框架不感知业务主键，只搬运 `Event::id()`。
    pub(crate) fn message_id_of(event: &serde_json::Value) -> Option<&str> {
        event.get("event_id").and_then(|v| v.as_str())
    }

    /// 收尾守卫：已 `Recalled` / `Cancelled` 的消息**不得被复活**
    ///
    /// 这两条状态是「不可复活终态」（`is_terminal()` 里除了 `Processed` 的那两个 ——
    /// `Processed` 可被重投覆盖回 `Pending` 是既有行为，见 `test_producer_on_failed_*`）：
    ///
    /// | 结局 | 被覆盖的后果 |
    /// |---|---|
    /// | `Recalled`（撤回） | 撤回痕迹消失（徽章退回「已处理」）；`on_failed(Retry)` 把它写回 `Pending` ⇒ 重投复活 ⇒ **撤回被静默撤销** |
    /// | `Cancelled`（用户取消） | 「已取消」痕迹被抹成 `Processed` / 写回 `Pending` ⇒ 用户刚喊停又跑一轮 |
    ///
    /// 消息被撤回/取消后，它的事件仍会在队列里走完（Phase 1 不动物理队列）：
    /// 出队时被消费者跳过 → `ack` → 框架回调 `on_consumed`；若走错路还会回调
    /// `on_failed(Retry)`。所以两条收尾路径都要过这道守卫。
    ///
    /// 返回命中的状态（`None` = 不是这两种终态，可以继续写）。
    ///
    /// 读-判-写之间理论上存在与「撤回/取消写入」交错的窗口，但两者都是低频动作，
    /// 且窗口内两侧都只会把状态推向各自的终态，实践中不构成问题；若要严格消除，
    /// 需在 DAO 层加条件更新（本期不做，YAGNI）。
    async fn non_revivable_terminal_status(
        &self,
        ctx: &RequestContext,
        message_id: &str,
    ) -> Result<Option<MessageStatus>> {
        Ok(self
            .message_dao
            .query(
                ctx.clone(),
                MessageQuery {
                    id: Some(message_id.to_string()),
                    status_in: Some(vec![MessageStatus::Recalled, MessageStatus::Cancelled]),
                    limit: Some(1),
                    ..Default::default()
                },
            )
            .await?
            .into_iter()
            .next()
            .map(|po| po.status))
    }
}

/// `message.created` 的归属：业务收尾由**拥有这份状态的那个对象自身**完成
///
/// 这就是「生产者对象 = 拥有该 topic 业务收尾能力的对象本身」的一个实例 ——
/// 不新建 `MessageCreatedProducer`，因为那只会把 DAL 已有的能力再包一层。
///
/// 搬进来的两个方法体原本是 `consumer/message.rs` 的 `Consumer::ack` / `nack`：
/// 搬走后消费者只剩「把消息送到 Agent / 让 Agent 沉淀」，投递生命周期完全归
/// 框架（判定 ack/nack）+ 生产者（业务持久化）。消费者的 `Arc<dyn MessageDal>`
/// 依赖也从「写状态」缩回到「读消息」。
#[async_trait::async_trait]
impl Producer for MessageDalImpl {
    fn name(&self) -> &str {
        "message_dal"
    }

    fn topic(&self) -> EventTopic {
        EventTopic::MessageCreated
    }

    /// 已被消费侧领走 → 消息置 `Processing`
    ///
    /// ⚠️ 直投快通道的反射消息不经过本回调（写路径不发布 `message.created`），因此
    /// 保持 `Pending`，由旁路循环真正消费时再翻终态（见 `handle_guidance` /
    /// `ReflexInbox::drain`）；经强队列的竞态消息照常置 `Processing`。
    ///
    /// 补上这一端后，`messages.status` 才真正四态齐全：「排队中」与「正在跑」在库里
    /// 可区分（`recall_message` 判撤回路径、重投扫描、运维排障都依赖这个区分）。
    ///
    /// ⚠️ 每次重试都会再调一次 ⇒ 幂等是天然满足的（写的都是同一个状态值）。
    ///
    /// ⚠️ 返回 `Err` 不改变投递结论（框架只记日志）：状态回写失败的消息仍是 `Pending`，
    ///    下一轮重投扫描会捞它，而队列防重保证不会因此重复唤醒 —— **可观测性改进
    ///    不会反过来吃掉可用性**。
    async fn on_started(&self, ctx: &RequestContext, event: &serde_json::Value) -> Result<()> {
        let Some(message_id) = Self::message_id_of(event) else {
            return Ok(());
        };

        // 终态守卫（第三条必经路径）：`update_status` 是无条件的 UPDATE，
        // 若不挡，`Recalled`（撤回竞态）/ `Processed`（重投撞车）/ `Cancelled`
        // （用户取消后事件仍排在队列里）会被覆盖成 `Processing`。
        // 项目里 `on_consumed` / `on_failed` 已各守一道，这里是第三个写入点。
        let Some(message) = self
            .find_by_id_with_recalled(ctx.clone(), message_id)
            .await?
        else {
            return Ok(());
        };
        if message.po.status.is_terminal() {
            log_info!(
                ctx,
                "message_terminal",
                message_id = %message_id,
                status = ?message.po.status,
                "消息已到终态，跳过 on_started 的 Processing 写入"
            );
            return Ok(());
        }

        self.update_status(ctx.clone(), message_id, MessageStatus::Processing)
            .await
    }

    /// 启动恢复：把所有 `Processing` 孤儿重置回 `Pending`
    ///
    /// 论证：AOP 队列是**纯内存**的，进程刚起来时队列里不可能有事件 ⇒ 库里任何
    /// `Processing` 必然是上一世 worker 崩溃 / 进程被杀的残留（那时 `on_consumed`
    /// 与 `on_failed` 都不会被调用，没人会收拾它们）。
    ///
    /// 天然幂等：`start_all` 只会成功执行一次，重复跑也只是把已经是 `Pending` 的
    /// 再写一次同值。
    async fn recover(&self, ctx: &RequestContext) -> Result<()> {
        let orphaned = self
            .list_by_status(ctx.clone(), vec![MessageStatus::Processing], None)
            .await?;

        if orphaned.is_empty() {
            return Ok(());
        }

        let ids: Vec<String> = orphaned.iter().map(|m| m.po.id.clone()).collect();
        for message in &orphaned {
            self.update_status(ctx.clone(), &message.po.id, MessageStatus::Pending)
                .await?;
        }

        sys_info!(
            &ctx,
            "message_recover",
            "启动恢复：{} 条 Processing 孤儿已重置为 Pending（上一世 worker 崩溃 / 进程重启）: {:?}",
            ids.len(),
            ids
        );
        Ok(())
    }

    /// 框架事件生命周期终结（成功 **或** 被放弃）——**不再写消息状态**。
    ///
    /// 终态由真正处理的那条业务路径负责：正常唤醒完成、旁路循环拉取、用户投递成功。
    /// 框架 ack 只表示「事件处理完了」，不能把「送达快通道」误当成「已消费」。
    async fn on_consumed(&self, _ctx: &RequestContext, _event: &serde_json::Value) -> Result<()> {
        Ok(())
    }

    /// 本次尝试失败：**按消费者给出的结论**决定底层数据怎么改
    ///
    /// 这里不做任何终局判定 —— 重试还是放弃由 `MessageConsumer::decide_retry`
    /// 回答（默认策略：永久性错误码 / 累计 8 次），本方法只收结论：
    /// - `Retry` → 消息置回 `Pending`：否则它会停在 `Processing` 上，本轮的
    ///   `recover`（启动恢复）能救它，但当轮之内就是死路一条；
    /// - `Discard` → 消息置 `Failed`（终态）：不再依赖 ack 收尾，也不会被启动恢复复活。
    async fn on_failed(
        &self,
        ctx: &RequestContext,
        event: &serde_json::Value,
        _err: &str,
        decision: RetryDecision,
        _attempt: u32,
    ) -> Result<()> {
        if decision == RetryDecision::Discard {
            if let Some(message_id) = Self::message_id_of(event) {
                // 非终态才落 `Failed`：覆盖 Pending / Processing（on_started 写库失败时
                // 仍是 Pending），已 Recalled / Processed / Cancelled 的不覆盖。
                if let Some(message) = self
                    .find_by_id_with_recalled(ctx.clone(), message_id)
                    .await?
                    && !message.po.status.is_terminal()
                {
                    self.update_status(ctx.clone(), message_id, MessageStatus::Failed)
                        .await?;
                }
            }
            return Ok(());
        }
        if let Some(message_id) = Self::message_id_of(event) {
            // 终态守卫：`Retry` 分支不得把已 `Recalled` / `Cancelled` 的消息写回 `Pending`
            // （否则下一次启动恢复 / 重投会把它复活 —— 撤回被静默撤销、取消被撤销后
            // 再唤醒一轮）。两者同为 `is_terminal()` 里的「不可复活」终态。
            if let Some(status) = self.non_revivable_terminal_status(ctx, message_id).await? {
                log_info!(
                    ctx,
                    "message_terminal",
                    message_id = %message_id,
                    status = ?status,
                    "消息已终态（Recalled/Cancelled），跳过 on_failed 的 Pending 写回"
                );
                return Ok(());
            }
            self.update_status(ctx.clone(), message_id, MessageStatus::Pending)
                .await?;
        }
        Ok(())
    }
}

/// 发布 `message.created` 事件（`save_message` 与 `republish_created` 的唯一构造点）
///
/// 两者必须共用同一份构造逻辑：字段口径一旦漂移，重投出去的事件会与首次投递
/// 长得不一样（少 `project_id` ⇒ 消费侧补不出项目上下文，少 `task_id` ⇒ 门闩口径
/// 不同），而这种差异只在「重投」这条低频路径上暴露，极难发现。
async fn publish_message_created(ctx: &RequestContext, message: &Message) {
    let event = MessageCreatedEvent {
        message_id: message.id().to_string(),
        project_id: message.project_id().map(|s| s.to_string()),
        task_id: message.task_id().map(|s| s.to_string()),
        from_id: message.from_id().to_string(),
        from_role: message.from_role() as i32,
        to_id: message.to_id().to_string(),
        to_role: message.to_role() as i32,
        message_type: message.message_type() as i32,
        content: message.content().to_string(),
        created_at: message.created_at(),
    };
    aop::publish(ctx, event).await;
}

/// 反射快通道直投的**前置条件判定**（五门）
///
/// 与 [`try_deliver_to_reflex`] 共用同一份判据：本函数回答「这条消息**具备**走
/// 快通道的全部前置条件吗」，`try_deliver_to_reflex` 在此基础上再真的投一次。
///
/// # 为什么抽出来
///
/// 语音侧 `AsrResponse::injected` 要如实回答「这条转写有没有被直投进 reflex.input」。
/// handler 拿不到 `try_deliver_to_reflex` 的返回值（它私有，且在写路径内部被调），
/// 若就地重写一套判据，两处口径迟早漂移（少判一门 = 把「可能没发」包装成「发了」）。
/// 抽成一处之后，**判据源唯一**：dal 判定用，handler 报值也用。
///
/// # 语义边界（写在最前面，别读漏）
///
/// `true` 只表示**前置条件齐备**（五门全命中），**不表示
/// `relay_message_guidance` 已成功**。直投失败会 `log_warn` 后回退强队列，
/// 消息仍然可达 —— 「注入未成功」≠「消息丢失」。
///
/// # 五门
///
/// | # | 门 | 说明 |
/// |---|---|---|
/// | 1 | `to_role == Agent` | 由调用方保证（本函数只判 agent 维度，见参数说明） |
/// | 2 | `get_focus(agent_id) == Reflex` | 这个 Agent 的注意力焦点是不是在反射通路（主路） |
/// | 3 | `get_state(agent_id) != Resting` | 沉淀（全局静默）期间任何通路都不接快通道 |
/// | 4 | `ReflexHost::global().context(agent_id).is_some()` | 必须有绑定上下文 |
/// | 5 | `binding.accepts(project_id, task_id)` | 消息须**显式携带并两侧匹配**会话上下文（未声明或别的上下文走常规通路） |
///
/// 门 2/3/5 的实际判定由 [`crate::pkg::reflex::routes_to_reflex`] 统一提供
/// （与强队列出队门禁 `MessageConsumer::can_dequeue_for`、消费端改道
/// `handle_agent_message` 共用同一份判据），本函数只负责补齐门 4「有绑定」与门 1 的
/// 调用约定。第 1 门（收件人角色）不在本函数里：它由调用方在拿到 `Message` / 明确
/// 收件人时就已确定，重复判只会制造「同一个条件两处实现」。
pub(crate) fn reflex_shortcut_eligible(
    agent_id: &str,
    project_id: Option<&str>,
    task_id: Option<&str>,
) -> bool {
    // 门 4：必须有绑定上下文（会话绑定不存在时不算实时快通道消息）
    let Some(binding) =
        crate::service::domain::runtime::soma_business::ReflexHost::global().context(agent_id)
    else {
        return false;
    };
    // 门 2~5（焦点在反射 + 非全局静默 + 命中绑定上下文）与出队门禁 / 改道共用同一判据
    crate::pkg::reflex::routes_to_reflex(
        &AgentRuntimeStateManager::global(),
        agent_id,
        project_id,
        task_id,
        Some(&binding),
    )
}

/// 反射快通道直投：Agent 处于反射模式时，把消息作为上行指导信号直接投进会话队列。
///
/// 快通道是**实时对话**语义（best-effort）：没有会话 / 队列满就丢，不重投；
/// 旁路每轮调 LLM 前会按游标拉最新消息兜底，所以丢的只是「触发信号」不是消息本身。
/// 命中返回 true —— 调用方应跳过 `message.created`（强队列）；消息状态不改，
/// 等旁路真正消费时再翻 `Processed`（见 `handle_guidance` / `ReflexInbox::drain`）。
async fn try_deliver_to_reflex(ctx: &RequestContext, message: &Message) -> bool {
    if message.to_role() != MessageRole::Agent {
        return false;
    }
    let agent_id = message.to_id();
    // 门 2~5 抽到 `reflex_shortcut_eligible`：与语音侧 `AsrResponse::injected`
    // 共用同一份判据（判据源唯一，见该函数文档）。本函数的**公开行为零变化**。
    if !reflex_shortcut_eligible(agent_id, message.project_id(), message.task_id()) {
        return false;
    }
    // 跨组织委派仍走强队列：它要转交远端 Agent，不是本地实时对话。
    if message.from_role() == MessageRole::User {
        use common::mention::{MentionKind, extract_mentions};
        let federated = extract_mentions(message.content())
            .into_iter()
            .any(|m| m.kind == MentionKind::Agent && m.org.is_some());
        if federated {
            return false;
        }
    }
    match crate::service::domain::runtime::soma_business::ReflexHost::global()
        .relay_message_guidance(
            ctx,
            agent_id,
            message.id(),
            message.from_id(),
            message.from_role(),
            message.project_id(),
            message.task_id(),
        )
        .await
    {
        Ok(()) => true,
        Err(e) => {
            // 快通道不可用（input producer 未启动等）：回退强队列，保持原有可达性
            log_warn!(
                ctx,
                "reflex_input_relay_failed",
                agent_id = %agent_id,
                message_id = %message.id(),
                err = %e,
                "反射消息直投失败，回退强队列"
            );
            false
        }
    }
}
