//! Handler: `POST /api/v1/voice/asr` —— 耳朵（一段音频字节 → 一段文本）
//!
//! # 契约由本层定稿
//!
//! 请求体是**中立形状**，不是 DashScope 报文：
//!
//! ```json
//! { "audio_base64": "<base64 原始字节>",
//!   "declared_format": "webm",
//!   "declared_mime": "audio/webm;codecs=opus",
//!   "agent_id": "000000006aae6de3bbb3f4d0" }
//! ```
//!
//! 响应（走本仓既有 `ApiResponse` 信封）：
//!
//! ```json
//! { "text": "...", "sentences": ["..."], "provider_id": "...", "model_name": "...",
//!   "bytes": 19953, "magic16": "1a45dfa39f428681",
//!   "message_id": "msg_...", "injected": true }
//! ```
//!
//! # 转写闭环（B3）：转写 → message → reflex.input
//!
//! 「语音只是一种输入形态」的机制实现就在这一层收口：
//!
//! 1. 转写成功且非空 ⇒ 调 `ReflexAudioBridge::deliver_transcript` **落一条 message**
//!    （本层不 INSERT、不绕过 bridge 直调 message domain——否则会造出第二处落库点）；
//! 2. 落库之后**投递不需要本层做任何事**：`dal::message::try_deliver_to_reflex`
//!    在写路径上按「Agent 处于 Reflex 模式 + 绑定上下文命中」把 message_id 直投
//!    `reflex.input`（零框架改动）；
//! 3. 转写为空 ⇒ **不落 message、不注入**（空转写是「没说话」，不是「说了空话」——
//!    一条空消息会唤醒一次大脑，白烧一次完整思考成本）。
//!
//! ## `injected` 到底是什么意思（**别读漏这一段**）
//!
//! `injected == true` 表示本消息具备**快通道直投的全部前置条件**（第五门前置判定
//! `dal::message::reflex_shortcut_eligible` 全命中），**不表示
//! `relay_message_guidance` 已成功**。直投失败会 `log_warn` 后回退强队列
//! （`dal/message.rs` 那段 `Err(e) => false` 分支），消息仍然可达 ——
//! **「注入未成功」≠「消息丢失」**。
//!
//! 判据源唯一：本文件**不自己复刻**门禁，直接调 dal 侧那个函数（A 路线）。
//!
//! ## 已知缝（如实登记，本单不修）
//!
//! 既有的第 6 道门——`from_role == User` 且正文含 `@org/agent` 跨组织提及时
//! `return false`——本层**不判**：语音转写里出现该形态概率极低，而判它要重跑
//! mention 解析。该情形下 `injected` 会报 `true` 而实际未注入。
//!
//! # 三条设计决定，都是实测逼出来的
//!
//! 1. **不接收 `model` 参数**：前端源码注释自认「不该替服务端挑模型」。服务端按
//!    `capability=Asr` 选路。
//! 2. **`declared_*` 只用于留痕，不参与校验**：2026-12-11 单变量探针已证下游按
//!    **字节魔数**嗅探（mp3 与 WebM/Opus 在同一份 `format="wav"` 声明下都被正确
//!    转写）。拦 mime 会拦下刚被证明能直通的合法 WebM（判据 B1-5）。
//! 3. **`bytes` / `magic16` / `provider_id` 是可诊断字段**：用来二分「声明≠字节」
//!    与「内容不可识别」两类失败——厂商对两者回的是同一个 2 字节 `{}`，不靠这三个
//!    字段根本分不开。

use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::pkg::provider::audio::magic16_hex;
use crate::service::dao::audio::AsrDao;
use crate::service::dao::audio::AsrDaoImpl;
use crate::service::domain::runtime::reflex_audio_bridge::ReflexAudioBridge;
use crate::service::domain::runtime::reflex_audio_bridge::TranscriptDelivery;
use axum::Extension;
use axum::Json;
use base64::Engine;
use common::api::ApiResponse;
use common::enums::MessageRole;
use common::enums::ModelCapability;
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// 构造带 `kind` 判别字段的错误
///
/// 与 `pkg::adapter::audio::kind_error` **同形**（那边是模块私有 fn，跨模块取不到）。
/// 三处细节必须一致，否则同一类失败会有两种错误形状：
/// 1. 判别值写在 `field.extra["kind"]`（`ErrorField::get("kind")` 能读）；
/// 2. 用 `with_field` 而不是 `err.field = Some(...)`——后者要绕过私有模块；
/// 3. **不要写 `if let Some(field) = err.field.as_mut()`**：`Error::new` 的
///    `field` 初值是 `None`，这样写会静默跳过，错误还在但判别值丢了。
fn kind_error(kind: &str, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert(
        "kind".to_string(),
        serde_json::Value::String(kind.to_string()),
    );
    Error::new(ErrorCode::InvalidRequest, message).with_field(field)
}

/// ASR 请求体（中立契约，不是厂商报文）
#[derive(Debug, Clone, Deserialize)]
pub struct AsrRequest {
    /// base64 编码的**原始音频字节**（前端把采集到的字节直接编上来）
    pub audio_base64: String,
    /// 采集侧声明的容器格式（**只留痕，不校验**）
    #[serde(default)]
    pub declared_format: Option<String>,
    /// 采集侧声明的 MIME（**只留痕，不校验**）
    #[serde(default)]
    pub declared_mime: Option<String>,
    /// **收件 Agent**（这段话说给谁听）。必填，但**故意不靠 serde 拒绝**。
    ///
    /// # 为什么是 `Option<String>` 而不是 `String`
    ///
    /// `pub agent_id: String` 会让缺字段走 axum 的默认反序列化错误——那个形状
    /// 不是本仓 `kind_error` 形状（判别值在 `field.extra["kind"]`）。同一类失败
    /// 出现两种错误形状，调用方就没法用一条规则分诊。所以这里 `#[serde(default)]`
    /// 收成 `Option`，再在 `handle_asr_with` 里显式 `ok_or_else(kind_error(...))`。
    ///
    /// # 为什么必填（不是可选）
    ///
    /// `ctx.agent_id` 在 HTTP 路径上**恒为 `None`**——`RequestContext::from_headers`
    /// 不读任何 agent 维度头部（`common::constants::http_header` 里没有 `AGENT_ID`）。
    /// 也就是说「说给谁」在入口处**没有第二个来源**，可选就等于「有时不知道说给谁」，
    /// `injected` 的语义会退化成「可能没发」。
    #[serde(default)]
    pub agent_id: Option<String>,
    /// **通话上下文：项目 ID**（可选，与 `task_id` 成对出现才有意义）
    ///
    /// 拨号成功后由前端把 `/voice/call/start` 返回的 `project_id` / `task_id` 回填到
    /// 每一次 ASR 请求上（C6 负责前端回填）。带上之后，这条转写消息就落在**这次通话
    /// 那个任务**名下，而不是默认对话的游离消息。
    ///
    /// # 为什么必须是 `Option`（不是必填）
    ///
    /// 老调用方（B1/B3 时期的报文）不带这两个字段，行为必须与今天**逐字一致**：
    /// 不传 ⇒ `None` ⇒ `ReflexContext::accepts(None, None) == true`（默认对话的游离
    /// 消息归本会话，既有语义）。加必填等于给所有既有调用方返 400。
    #[serde(default)]
    pub project_id: Option<String>,
    /// **通话上下文：任务 ID**（可选，与 `project_id` 成对使用）
    ///
    /// ⚠️ 只有一半（只传 project 或只传 task）时，**两处一律按「未指定」处理**：
    /// 半绑定会让消息落到「有项目没任务」的悬空上下文里，比不传更糟。
    /// 收敛逻辑见 [`call_context`]——两处（落库 + 注入判定）**共用同一份返回值**。
    #[serde(default)]
    pub task_id: Option<String>,
}

/// 把请求体里的 `project_id` / `task_id` 收敛成**一对**可用上下文
///
/// # 为什么要有这个函数（而不是就地取两个 `Option`）
///
/// 这两个值在 `handle_asr_with` 里有**两个消费点**：
/// 1. `TranscriptDelivery.project_id / task_id`（消息落到哪个上下文）；
/// 2. `reflex_shortcut_eligible(agent_id, project_id, task_id)`（注入前置判定）。
///
/// 两处各写一遍「非空判断 + 半绑定收敛」，迟早漂移成一处实一处 `None` ——
/// 那会让「消息落在通话任务里」与「判定它属于本会话」两个结论打架：消息真落进了
/// 任务，判定却按「无上下文」算，`injected` 报 `true` 而 `binding.accepts` 判 `false`。
/// 这正是 C4-5 要钉的假绿点。
///
/// 收敛成一次返回值，**两处只能引用同一个变量**，结构上就没有第二条赋值路径。
///
/// # 收敛规则
///
/// - 两侧都非空 ⇒ `Some((project, task))`
/// - 任一为空/纯空白 ⇒ `None`（**半绑定按未指定处理**，不猜另一半）
fn call_context(request: &AsrRequest) -> Option<(String, String)> {
    fn pick(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }
    Some((
        pick(&request.project_id)?.to_string(),
        pick(&request.task_id)?.to_string(),
    ))
}

/// ASR 响应体
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrResponse {
    /// 整段转写文本
    pub text: String,
    /// 上游分句
    pub sentences: Vec<String>,
    /// 实际调用的 provider（可诊断）
    pub provider_id: String,
    /// 实际调用的模型名（可诊断）
    pub model_name: String,
    /// 收到的音频字节数（可诊断）
    pub bytes: usize,
    /// 音频前 16 字节的 hex（可诊断：一眼看出容器族对不对得上声明）
    pub magic16: String,
    /// 转写落库后那条 message 的 id；`None` = 没有落库（空转写 / 无不一致 / 无发送人）
    ///
    /// 「没有落库」不是错误：空转写本来就该零新增。调用方据此区分
    /// 「说了话且记下来了」与「没说话」。
    pub message_id: Option<String>,
    /// 快通道直投的**前置条件判定值**（五门全命中为 `true`）
    ///
    /// ⚠️ 这是**判定值，不是投递回执**。`true` 表示具备直投的全部前置条件，
    /// **不表示 `relay_message_guidance` 已成功**。直投失败会 `log_warn` 后回退
    /// 强队列，消息仍然可达——「注入未成功」≠「消息丢失」。
    ///
    /// 判据源唯一：`dal::message::reflex_shortcut_eligible`（与
    /// `try_deliver_to_reflex` 共用同一份）。**不许**简化成只判 `mode == Reflex`：
    /// 那会让 Resting 态、无绑定时也报 `true`，等于把「可能没发」包装成「发了」。
    pub injected: bool,
}

/// 选路用的 provider 元信息（与 DAO 解耦，测试可自由给值）
#[derive(Debug, Clone)]
pub struct ProviderMeta {
    pub id: String,
    pub model_name: String,
}

/// 核心逻辑：**可测的薄壳**（测试传 DAO 替身 + 任意 meta，不打真下游）
///
/// 判据 B1-2 的证据落点就是这里：用计数替身断言「`transcribe` 真的被调了 1 次」，
/// 而不是断言返回值形状——形状对了但根本没发请求，是最典型的假绿。
/// # 参数里的 `bridge`
///
/// `None` = 只做转写、不落库（既有 B1 用例与「语音通道未装配」场景）。
/// `Some` = 转写成功后落 message 并按五门算 `injected`（生产路径）。
pub async fn handle_asr_with(
    dao: &dyn AsrDao,
    bridge: Option<&ReflexAudioBridge>,
    ctx: RequestContext,
    meta: &ProviderMeta,
    params: AsrRequest,
) -> Result<AsrResponse> {
    // 收件人先判：它是**契约层**的必填项，比音频格式错误更早失败才有诊断价值。
    // 用 kind_error 而不是让 serde 拒（理由见 `AsrRequest::agent_id` 的 doc）。
    let agent_id = params
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            kind_error(
                "missing_agent_id",
                "agent_id 必填：它指明这段语音说给哪个 Agent（HTTP 路径上没有第二来源，服务端不猜）"
                    .to_string(),
            )
        })?
        .to_string();

    // 空体就地拒绝：base64 `""` 解出来是 0 字节，发到下游只会换回一个无法归因的 400。
    // 与 provider 侧的 `empty_audio` 判据**不重复**：这里拦的是「请求体里没带音频」，
    // provider 拦的是「解出来的字节为 0」（例如上游被别的中间件截断）。
    let audio = base64::engine::general_purpose::STANDARD
        .decode(params.audio_base64.as_bytes())
        .map_err(|error| {
            kind_error(
                "malformed_audio_base64",
                format!("audio_base64 不是合法的 base64：{error}"),
            )
        })?;

    if audio.is_empty() {
        return Err(kind_error(
            "empty_audio",
            "audio_base64 解码后为 0 字节：没有可转写的内容".to_string(),
        ));
    }

    // 留痕：声明的 format / mime **只记录、不判定**（B1-5）。
    // 与 provider 侧的入站留痕同源（那边记 model / format / 字节数 / 魔数）。
    let magic16 = magic16_hex(&audio);
    log_info!(
        &ctx,
        "voice_asr_inbound",
        "voice/asr inbound: declared_format={:?} declared_mime={:?} bytes={} magic16={}",
        params.declared_format,
        params.declared_mime,
        audio.len(),
        magic16
    );

    let transcript: AsrTranscript = dao.transcribe(ctx.clone(), &audio).await?;

    // 通话上下文：**在这里收敛一次**，两处消费点共用同一个 `Option`。
    // 半绑定（只给 project 或只给 task）由 `call_context` 收敛成 `None`。
    let call_context = call_context(&params);
    if params.project_id.is_some() || params.task_id.is_some() {
        log_info!(
            &ctx,
            "voice_asr_call_context",
            agent_id = %agent_id,
            project_id = ?params.project_id,
            task_id = ?params.task_id,
            accepted = call_context.is_some(),
            "语音请求携带通话上下文（半绑定按未指定处理）"
        );
    }

    // 转写 → message → reflex.input（B3）。
    let (message_id, injected) = deliver_transcript_message(
        bridge,
        &ctx,
        &agent_id,
        &transcript.text,
        call_context.as_ref(),
    )
    .await;

    Ok(AsrResponse {
        text: transcript.text,
        sentences: transcript.sentences,
        provider_id: meta.id.clone(),
        model_name: meta.model_name.clone(),
        bytes: audio.len(),
        magic16,
        message_id,
        injected,
    })
}

/// 把一次转写落成消息，并算出 `injected` 的前置条件判定值
///
/// # 三条边界
///
/// 1. **空转写不落库**——但**守卫不在本函数**：`deliver_transcript`（
///    `reflex_audio_bridge.rs:335-342`）首行就判 `is_enabled` 与 `text.trim().is_empty()`
///    双早退。本层**不重复实现**同一判据（判据源唯一，与红线 5 同一条纪律）。
///    实测：在本层加一份同样的守卫，缺陷注入删掉它时行为完全不变 ⇒ 它没有独立
///    判别力，属于冗余，已删。
/// 2. **没有发送人就不落库**：`from_id` 是真实说话人，`ctx.user_id()` 为空时宁可
///    不落也不冒充 `System`——红线条 1「消息是唯一事实源」说的是**正文可信**，
///    主语同样不能编。这一处是**本层独有**的判据（bridge 不知道语境）。
/// 3. **`bridge` 为 `None` 时只转写不落库**（B1 既有用例 / 语音通道未装配）。
///
/// # C5：为什么是 `pub(crate)` 而不是 `pub`
///
/// WS 通话入口（`call_session.rs`）与 HTTP 入口（本文件的 `handle_asr_with`）**必须
/// 共用同一个落库函数**——第二处落库点是假绿的温床（C5-5 的判据就是「`handlers/voice/`
/// 子树内 message 写入路径只有一处」）。所以提权到 crate 可见，但**不对 crate 外暴露**：
/// 语音落库的形状由本模块定义，外部没有第二个消费者。
///
pub(crate) async fn deliver_transcript_message(
    bridge: Option<&ReflexAudioBridge>,
    ctx: &RequestContext,
    agent_id: &str,
    text: &str,
    call_context: Option<&(String, String)>,
) -> (Option<String>, bool) {
    let Some(bridge) = bridge else {
        return (None, false);
    };
    let Some(from_id) = ctx.user_id() else {
        log_warn!(
            ctx,
            "voice_asr_no_sender",
            agent_id = %agent_id,
            "转写不落库：请求上下文没有 user_id，无法确定真实说话人"
        );
        return (None, false);
    };

    // 两处 context 入参**唯一赋值点**（C4-5）：下面 `delivery` 与
    // `reflex_shortcut_eligible` 都只读这两个绑定，没有第二条赋值路径。
    let (project_id, task_id) = match call_context {
        Some((project_id, task_id)) => (Some(project_id.as_str()), Some(task_id.as_str())),
        // 不带通话上下文（老调用方）⇒ 按「默认对话的游离消息归本会话」处理
        // （`ReflexContext::accepts(None, None) == true`，既有语义），能正常注入。
        None => (None, None),
    };

    let delivery = TranscriptDelivery {
        text,
        to_agent_id: agent_id,
        from_id,
        from_role: MessageRole::User,
        project_id,
        task_id,
    };
    match bridge.deliver_transcript(ctx.clone(), delivery).await {
        Ok(Some(message_id)) => {
            // 门 1（to_role == Agent）由 `deliver_transcript` 的 `send_to_agent`
            // 构造保证：收件人就是 agent_id，角色必为 Agent。门 2~5 走 dal 的
            // 同一份判据（判据源唯一，见 `reflex_shortcut_eligible` 的 doc）。
            // 同一份 `project_id` / `task_id`（上方唯一赋值点）——禁止在这里重取
            // `params.project_id`：那会造出第二处口径，消息落的上下文与判定的上下文
            // 就能不一致（C4-5 的假绿源）。
            let injected = crate::service::dal::message::reflex_shortcut_eligible(
                agent_id, project_id, task_id,
            );
            log_info!(
                ctx,
                "voice_asr_transcript_delivered",
                agent_id = %agent_id,
                message_id = %message_id,
                project_id = ?project_id,
                task_id = ?task_id,
                injected = injected,
                "转写已落 message"
            );
            (Some(message_id), injected)
        }
        Ok(None) => (None, false),
        Err(error) => {
            // 落库失败不回滚转写：文本仍然值得交付给调用方，且**注入未成功 ≠ 消息丢失**
            // ——这里是「消息也没落成」，如实报 None + false，不假装成功。
            log_warn!(
                ctx,
                "voice_asr_transcript_delivery_failed",
                agent_id = %agent_id,
                err = %error,
                "转写落 message 失败"
            );
            (None, false)
        }
    }
}

/// 生产装配：按 `capability=Asr` 选路 → `AsrDaoImpl`
pub async fn build_dao(ctx: &RequestContext) -> Result<(Arc<dyn AsrDao>, ProviderMeta)> {
    // TODO(B3): handler 直连 DAL 是跳过 Domain 的越位（语音域 B3 落地时必须收回
    // Domain）。与 mod.rs 里 TTS 那条债同源。
    let provider = crate::service::dal::model_provider::dal()
        .get_default_provider_by_capability(ctx.clone(), ModelCapability::Asr)
        .await?
        .ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidRequest,
                "未配置可用的语音识别（ASR）provider：需要一个 capability=Asr、\
                 status=Normal 且 api_key 非空的记录"
                    .to_string(),
            )
        })?;
    let model_name = provider.po.model_name.clone();
    let provider_id = provider.po.id.clone();
    let transport: Arc<dyn crate::pkg::provider::audio_transport::AudioTransport> = Arc::new(
        crate::pkg::provider::audio_transport::ReqwestAudioTransport::new(
            crate::pkg::provider::audio::resolve_timeout(&provider.po),
        )?,
    );
    let dao: Arc<dyn AsrDao> = Arc::new(AsrDaoImpl::new(provider.po, transport));
    Ok((
        dao,
        ProviderMeta {
            id: provider_id,
            model_name,
        },
    ))
}

/// axum handler
pub async fn asr_handler(
    Extension(ctx): Extension<RequestContext>,
    Json(params): Json<AsrRequest>,
) -> Result<Json<ApiResponse<AsrResponse>>> {
    let (dao, meta) = build_dao(&ctx).await?;
    // 桥装配失败**不阻断转写**：转写成功本身有价值，丢了文本比丢一次注入更糟。
    // 降级后 `message_id=None` / `injected=false`，调用方一眼看得出「只转了没落」。
    let bridge = match crate::handlers::voice::bridge(&ctx).await {
        Ok(bridge) => Some(bridge),
        Err(error) => {
            log_warn!(
                &ctx,
                "voice_asr_bridge_unavailable",
                err = %error,
                "语音桥装配失败，本次转写只返回文本、不落 message"
            );
            None
        }
    };
    let response = handle_asr_with(dao.as_ref(), bridge.as_deref(), ctx, &meta, params).await?;
    Ok(Json(ApiResponse::success(response)))
}
