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

use super::{TTS_CALL_KIND, TtsDao, record_voice_call};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AudioChunk;
use crate::pkg::provider::audio_transport::AudioTransport;
use crate::pkg::provider::tts_provider;
use async_trait::async_trait;
use common::error::{Error, ErrorCode, Result};
use std::sync::Arc;

/// 嘴巴 DAO 实现：持有 provider 配置 + 一个 transport（真实现或替身）
#[derive(Debug, Clone)]
pub struct TtsDaoImpl {
    provider: ModelProviderPo,
    transport: Arc<dyn AudioTransport>,
}

impl TtsDaoImpl {
    /// 构造
    pub fn new(provider: ModelProviderPo, transport: Arc<dyn AudioTransport>) -> Self {
        Self {
            provider,
            transport,
        }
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
            .synthesize(self.transport.as_ref(), &self.provider, text)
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
                    "TTS failed: provider_id={} model={} voice={:?} error={:?}",
                    self.provider.id,
                    self.provider.model_name,
                    self.provider.config().voice,
                    error
                );
                Err(error)
            }
        }
    }
}
