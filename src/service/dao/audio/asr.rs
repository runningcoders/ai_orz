//! 耳朵（ASR）业务 DAO：`AsrDaoImpl`
//!
//! # 业务层只做两件事
//!
//! 1. **按 provider 分发**：`asr_provider(provider_type)` 拿协议实现（协议细节在
//!    `pkg/provider`，本文件不认识任何路径 / 头 / 报文字段）；
//! 2. **注入基建**：持有 `ModelProviderPo`（配置）+ `Arc<dyn AudioTransport>`（IO），
//!    调协议 trait 时把两者作参数传入。测试注入计数替身即可证明「没发生」。
//!
//! 厂商业协议差异收敛在 `pkg/provider` 的 provider struct 里，加新语音厂商不动 DAO。
//! 厂商名不出现在 DAO 命名里——这里只有「耳朵 DAO」一种业务能力。

use super::AsrDao;
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::pkg::provider::asr_provider;
use crate::pkg::provider::audio_transport::AudioTransport;
use async_trait::async_trait;
use common::error::Result;
use std::sync::Arc;

/// 耳朵 DAO 实现：持有 provider 配置 + 一个 transport（真实现或替身）
#[derive(Debug, Clone)]
pub struct AsrDaoImpl {
    provider: ModelProviderPo,
    transport: Arc<dyn AudioTransport>,
}

impl AsrDaoImpl {
    /// 构造
    pub fn new(provider: ModelProviderPo, transport: Arc<dyn AudioTransport>) -> Self {
        Self {
            provider,
            transport,
        }
    }
}

#[async_trait]
impl AsrDao for AsrDaoImpl {
    async fn transcribe(&self, audio: &[u8]) -> Result<AsrTranscript> {
        // 按厂商分发到协议实现；无实现时 DAO 入口自检，返回明确错误而非静默兜底。
        let protocol = asr_provider(self.provider.provider_type).ok_or_else(|| {
            common::error::Error::new(
                common::error::ErrorCode::UnsupportedOperation,
                format!(
                    "provider type {:?} 无耳朵（ASR）协议实现",
                    self.provider.provider_type
                ),
            )
        })?;
        protocol
            .transcribe(self.transport.as_ref(), &self.provider, audio)
            .await
    }
}
