//! 嘴巴（TTS）业务 DAO：`TtsDaoImpl`
//!
//! # 业务层只做两件事
//!
//! 1. **按 provider 分发**：`tts_provider(provider_type)` 拿协议实现（协议细节在
//!    `pkg/provider`，本文件不认识任何路径 / SSE 头 / 报文字段）；
//! 2. **注入基建**：持有 `ModelProviderPo`（配置）+ `Arc<dyn AudioTransport>`（IO），
//!    调协议 trait 时把两者作参数传入。测试注入计数替身即可证明「没发生」。
//!
//! 厂商业协议差异收敛在 `pkg/provider` 的 provider struct 里，加新语音厂商不动 DAO。
//! 厂商名不出现在 DAO 命名里——这里只有「嘴巴 DAO」一种业务能力。

use super::{AudioChunkStream, TTS_CALL_KIND, TtsDao, record_voice_call};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AudioChunk;
use crate::pkg::provider::audio_transport::AudioTransport;
use crate::pkg::provider::tts_provider;
use async_trait::async_trait;
use common::enums::VoiceStyle;
use common::error::{Error, ErrorCode, Result};
use std::sync::Arc;

/// 嘴巴 DAO 实现：持有 provider 配置 + 一个 transport（真实现或替身）
///
/// `voice_style` 是 Agent 级标准音色档位（业务语义，模型无关）：DAO 只做透传，
/// 由协议层按 provider 厂商翻译成下游 `input.voice`；`None` 跟随模型默认音色。
#[derive(Debug, Clone)]
pub struct TtsDaoImpl {
    provider: ModelProviderPo,
    transport: Arc<dyn AudioTransport>,
    voice_style: Option<VoiceStyle>,
}

impl TtsDaoImpl {
    /// 构造（未指定音色风格：跟随模型默认音色）
    pub fn new(provider: ModelProviderPo, transport: Arc<dyn AudioTransport>) -> Self {
        Self {
            provider,
            transport,
            voice_style: None,
        }
    }

    /// 附带 Agent 级标准音色档位（由 `SensesDal::mouth_dao` 从 `Senses` 传入）
    pub fn with_voice_style(mut self, voice_style: Option<VoiceStyle>) -> Self {
        self.voice_style = voice_style;
        self
    }

    /// 当前生效的标准音色档位
    pub fn voice_style(&self) -> Option<VoiceStyle> {
        self.voice_style
    }
}

#[async_trait]
impl TtsDao for TtsDaoImpl {
    async fn synthesize(&self, ctx: RequestContext, text: &str) -> Result<Vec<AudioChunk>> {
        // 按厂商分发到协议实现；无实现时 DAO 入口自检，返回明确错误而非静默兜底。
        let protocol = tts_provider(self.provider.provider_type).ok_or_else(|| {
            Error::new(
                ErrorCode::UnsupportedOperation,
                format!(
                    "provider type {:?} 无嘴巴（TTS）协议实现",
                    self.provider.provider_type
                ),
            )
        })?;
        let started = std::time::Instant::now();
        let result = protocol
            .synthesize(
                self.transport.as_ref(),
                &self.provider,
                text,
                self.voice_style,
            )
            .await;
        match result {
            Ok(chunks) => {
                // 空文本早退（协议层 O8）不发请求，因此也不该计一次调用：
                // 块序列为空且未发生往返时没有计量可言。
                if !chunks.is_empty() {
                    record_voice_call(&ctx, &self.provider, TTS_CALL_KIND, started).await;
                }
                Ok(chunks)
            }
            Err(error) => {
                log_warn!(
                    ctx,
                    "tts_synthesize",
                    "TTS failed: provider_id={} model={} voice={:?} style={:?} error={:?}",
                    self.provider.id,
                    self.provider.model_name,
                    self.provider.config().voice,
                    self.voice_style,
                    error
                );
                Err(error)
            }
        }
    }

    /// 流式合成：**覆写成真流式**，不走 trait 的「聚合后转流」默认实现
    ///
    /// 分发形态与 [`Self::synthesize`] 同构（同一个 `tts_provider` 入口、同一个
    /// `UnsupportedOperation` 自检），差别只在调的是 `synthesize_stream`。
    ///
    /// # 计量口径与聚合版的差异（刻意如此）
    ///
    /// 聚合版在整条流收完之后记一条 `model_call`。流式版**在这里不记**：
    /// 返回值是未消费的流，此刻既不知道会不会失败，也不知道积了多少字节——
    /// 在 `Ok(stream)` 的瞬间记账等于「发起即计费」，与聚合版口径冲突。
    /// 计量的正确落点是**流被消费完**的那一刻，由消费方（SSE handler 或后续
    /// B3 播放装配）按实际产出决定；本单只交出流，不抢先记账。
    ///
    /// 因此本函数**不使用** `ctx`（形参留名 `_ctx` 是显式声明「刻意不用」，
    /// 不是漏写）；错误分支的留痕仍由 provider 层负责。
    ///
    /// # 空文本的终结帧在**这里**产出（全仓唯一产出点）
    ///
    /// `pkg::provider::audio::synthesize_stream` 的 O8 判据在空文本时早退，返回的是
    /// **零帧空流**（`stream::empty()`），**不含终结帧**。而流式契约要求「空 text 只发
    /// 终结帧」：前端播放队列靠 `last=true` 收尾，收到零帧会让它一直等不到收尾信号。
    ///
    /// 为什么不选另外两处（**别让下一个人再选错**）：
    /// - 不改 `pkg/provider/audio.rs` 的空分支：它同时被**聚合版** `synthesize` 消费，
    ///   改它会让 `TtsDao::synthesize("")` 从 `Ok(vec![])` 变成 `Ok(vec![terminal])`，
    ///   直接撞翻 O8 的既有断言（`dao/audio` 下有用例钉着 `vec![]`）。
    /// - 不在 `handlers/voice/tts_stream.rs` 判空：那会造出**第二个**判空点，与「本层
    ///   不需要额外判空」自相矛盾，且正是「口径分裂成两处、日后必然漂移」的形态。
    ///
    /// 空文本**不记** `model_call`：没有发生任何往返，与聚合版口径一致。
    async fn synthesize_stream(
        &self,
        _ctx: RequestContext,
        text: &str,
    ) -> Result<AudioChunkStream> {
        if text.trim().is_empty() {
            let terminal = AudioChunk {
                bytes: Vec::new(),
                seq: 0,
                last: true,
            };
            return Ok(Box::pin(futures_util::stream::iter(std::iter::once(Ok(
                terminal,
            )))));
        }

        let protocol = tts_provider(self.provider.provider_type).ok_or_else(|| {
            Error::new(
                ErrorCode::UnsupportedOperation,
                format!(
                    "provider type {:?} 无嘴巴（TTS）协议实现",
                    self.provider.provider_type
                ),
            )
        })?;
        protocol
            .synthesize_stream(
                self.transport.as_ref(),
                &self.provider,
                text,
                self.voice_style,
            )
            .await
    }
}
