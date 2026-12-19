//! Handler: `GET /api/v1/voice/tts/stream?text=` —— 嘴巴（文本 → SSE 音频块流）
//!
//! # 帧格式（**字段名逐字固定，改名等于让前端返工**）
//!
//! ```text
//! data: {"audio":"<base64>","seq":0,"last":false}
//! data: {"audio":"","seq":3,"last":true}
//! ```
//!
//! 三个字段名 `audio` / `seq` / `last` 与前端
//! `frontend/src/api/voice.rs::parse_tts_frame` 逐字对齐。
//!
//! # 三条不变量
//!
//! 1. **逐块吐，不聚合**：`TtsDao::synthesize_stream` 是逐块产出的流；`synthesize`
//!    是聚合版。本 handler 必须用流式那条——用聚合版等于把「首块到达即可开播」
//!    这个唯一收益丢掉，还多占一份整段内存。
//! 2. **终结帧 `last=true` 且 `audio=""`**：由 DAO / provider 层产出（前端播放队列
//!    认得这个形状）。**服务端不私吞终结帧**，也不自己补一个——补出来的会与流里
//!    已有那个重复。
//! 3. **空 text 只发终结帧，不调下游**：终结帧由
//!    `TtsDaoImpl::synthesize_stream` 产出（provider 层的 O8 只保证「不发请求」，
//!    它返回的是**空流、不含终结帧**——「空流」≠「只含终结帧的流」）。
//!    本层因此**不需要**额外判空：多一层判空就多一个可能与 DAO 口径漂移的地方。

use crate::pkg::RequestContext;
use crate::pkg::http::sse::keep_alive;
use crate::service::dao::audio::AudioChunkStream;
use crate::service::dao::audio::TtsDao;
use axum::Extension;
use axum::extract::Query;
use axum::response::sse::{Event, Sse};
use base64::Engine;
use futures_util::Stream;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::pin::Pin;

/// 裸事件流（`frames_stream` 的返回类型；SSE 包装前）
pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

/// SSE 流的具体类型
///
/// 不用 `impl Trait` 是因为它要嵌在 `Result<...>` 里，返回位置的嵌套 `impl Trait`
/// 不稳妥。别名里必须带上 `KeepAliveStream` 这一层——`Sse::keep_alive()` 会把
/// 内层流包成 `KeepAliveStream<...>`，漏掉它就是类型不匹配。
pub type SseStream = Sse<
    axum::response::sse::KeepAliveStream<
        Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>,
    >,
>;

/// 流式端点查询参数
#[derive(Debug, Clone, Deserialize)]
pub struct TtsStreamQuery {
    /// 待合成文本（URL 编码）
    #[serde(default)]
    pub text: String,
    /// 嘴巴所属 Agent（可选；缺省回落全局默认嘴巴）
    #[serde(default)]
    pub agent_id: Option<String>,
}

/// SSE 帧载荷 —— **字段名是契约，与 `frontend/src/api/voice.rs::parse_tts_frame` 对齐**
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TtsFrame {
    /// base64 音频字节（终结帧为空串）
    pub audio: String,
    /// 流内序号
    pub seq: u32,
    /// 是否终结帧
    pub last: bool,
}

/// 一块音频 → 一帧（纯函数；SSE 装配与单测共用**同一份**编码逻辑）
///
/// 单测断言「解析得回来」时用的就是它，因此测试覆盖的正是生产路径——
/// 这一条是 B1-3 证据链的关键：如果测试另写一份编码，那测的就不是生产代码。
pub fn chunk_to_frame(chunk: &common::api::voice::AudioChunk) -> TtsFrame {
    TtsFrame {
        audio: base64::engine::general_purpose::STANDARD.encode(&chunk.bytes),
        seq: chunk.seq,
        last: chunk.last,
    }
}

/// 块流 → **帧流**（`TtsFrame`，尚未编码成 SSE `Event`）
///
/// # 为什么先出帧、再出事件
///
/// SSE 的 `Event` 是私有字段结构，外部拿不到已写入的 `data`——测试若只能拿到
/// `Event` 就等于**无法断言帧内容**（只能断言「有事件」，那不足以证明字段名与
/// 类型对得上前端 `parse_tts_frame`）。
///
/// 拆成「帧流（可测、`serde` 可序列化）+ 一行 `.map(to_event)`」之后：
/// - 生产路径仍然只有**一份**帧构造逻辑（`chunk_to_frame`）；
/// - 判据 B1-3 可以直接对 `TtsFrame` 反序列化断言三个字段，
///   并且断言用的正是生产序列化器的输出。
///
/// # 错误处理口径
///
/// 流内 `Err` 项不转成自造的 SSE 错误事件，而是记录 warn 后结束流。理由：SSE 没有
/// 标准的「流内错误」语义，自造的 `event: error` 前端不认；连接正常关闭时前端队列
/// 能正确收尾（它靠 `last=true` 判断，不靠连接状态）。真正需要上报的失败由
/// **交出头之前**的 HTTP 状态码阶段表达（`build_stream` 的 `?`）。
pub fn frames_of(
    ctx: RequestContext,
    chunks: AudioChunkStream,
) -> Pin<Box<dyn Stream<Item = TtsFrame> + Send>> {
    Box::pin(futures_util::stream::unfold(
        (ctx, chunks),
        |(ctx, mut chunks)| async move {
            let item = chunks.next().await?;
            match item {
                Ok(chunk) => Some((chunk_to_frame(&chunk), (ctx, chunks))),
                Err(error) => {
                    log_warn!(
                        &ctx,
                        "voice_tts_stream",
                        "TTS 流内错误，终止本次 SSE：{:?}",
                        error
                    );
                    None
                }
            }
        },
    ))
}

/// 帧 → SSE 事件（生产路径唯一一处 `Event` 构造）
///
/// 返回 `Result<_, Infallible>` 以直接喂给 `Sse`：`Sse` 的 item 类型是
/// `Result<Event, E>`，本路径没有可表达的错误（序列化失败已降级为 `{}`），
/// 故用 `Infallible` 把「不可能失败」写进类型。
pub fn frame_to_event(frame: TtsFrame) -> Result<Event, Infallible> {
    // 序列化失败几乎不可能（三个原始类型字段）；仍不 panic——该帧降级为 `{}`
    // 比让已开始的连接 500 更符合「开始吐字节后不回头」。
    let payload = serde_json::to_string(&frame).unwrap_or_else(|_| "{}".to_string());
    Ok(Event::default().data(payload))
}

/// 块流 → SSE 事件流（`frames_of` + `frame_to_event` 的组合，无额外逻辑）
pub fn frames_stream(ctx: RequestContext, chunks: AudioChunkStream) -> EventStream {
    Box::pin(frames_of(ctx, chunks).map(frame_to_event))
}

/// 核心逻辑：**可测的薄壳**，返回**裸事件流**（不含 `Sse` 包装）
///
/// # 为什么返回裸流而不是 `Sse`
///
/// 判据 B1-3 要逐帧断言「能被 `parse_tts_frame` 同构解析」，而 `Sse` 的内层流
/// 没有公开的读取口（axum 只把它当响应体`.into_response()` 消费）。拆成
/// 「裸流（可测）+ `Sse` 包装（handler 里一行）」之后，测试驱动的正是生产用的
/// `frames_stream`，**没有第二份编码逻辑**。`keep_alive` 属于传输层，不参与判据。
pub async fn build_stream(
    dao: &dyn TtsDao,
    ctx: RequestContext,
    text: &str,
) -> common::error::Result<Pin<Box<dyn Stream<Item = TtsFrame> + Send>>> {
    let chunks: AudioChunkStream = dao.synthesize_stream(ctx.clone(), text).await?;
    Ok(frames_of(ctx, chunks))
}

/// 把裸事件流包成 axum 的 SSE 响应（生产路径唯一一处 `Sse` 装配）
pub fn into_sse(stream: EventStream) -> SseStream {
    Sse::new(stream).keep_alive(keep_alive())
}

/// axum handler
pub async fn tts_stream_handler(
    Extension(ctx): Extension<RequestContext>,
    Query(params): Query<TtsStreamQuery>,
) -> common::error::Result<SseStream> {
    let agent_id = params.agent_id.as_deref().unwrap_or("").trim();
    let dao = super::build_tts_dao(&ctx, agent_id).await?;
    let frames = build_stream(dao.as_ref(), ctx.clone(), &params.text).await?;
    Ok(into_sse(Box::pin(frames.map(frame_to_event))))
}
