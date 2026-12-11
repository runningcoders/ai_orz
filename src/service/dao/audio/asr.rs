//! ASR 出站实现：`AsrGateway`（组合 transport + codec）
//!
//! 一次 `transcribe` 的分步：
//!
//! 0. **校验协议**（红线 1）：ASR 只承载 DashScope 原生族，配错在发字节前判死
//! 1. **校验** `base_url` 非空（红线 3）→ 失败即返回，**零请求**
//! 2. 组报文：`codec::encode_asr_request`（纯函数，`parameters.format` 恒下发）
//! 3. 发送：`AudioTransport::send`（唯一 IO 点，带预算守卫）
//! 4. 判状态码：非 2xx → `Err` 且带 status（判据 O4）
//! 5. 解码：`codec::decode_asr_response`（malformed 全分支，判据 O5）
//!
//! `synthesize` 在本实例上返回 `UnsupportedOperation`（`capability=Asr` 的 provider
//! 没有 `config.voice`、`model_name` 也不是 TTS 模型；真去合成只会拿到下游 400）。
//! 语义见 `mod.rs` 的「一个 trait 两个方向」。
//!
//! 判据落位：**O1** 报文形状 / **O2** base_url 不兜底 / **O3** 超时 / **O4** 非 200。

use super::{
    AudioGateway, AudioHttpBody, AudioHttpRequest, AudioTransport, build_headers,
    ensure_success_status, protocol_mismatch, resolve_base_url, resolve_protocol, resolve_timeout,
    send_with_timeout, unsupported_direction,
};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::adapter::audio::{
    ASR_PATH, AsrTranscript, AudioChunk, decode_asr_response, encode_asr_request,
};
use async_trait::async_trait;
use common::enums::{AudioProtocol, ModelCapability};
use common::error::Result;
use std::sync::Arc;

/// ASR gateway：持有 provider 配置 + 一个 transport（真实现或替身）
#[derive(Debug, Clone)]
pub struct AsrGateway {
    provider: ModelProviderPo,
    transport: Arc<dyn AudioTransport>,
}

impl AsrGateway {
    /// 构造
    pub fn new(provider: ModelProviderPo, transport: Arc<dyn AudioTransport>) -> Self {
        Self {
            provider,
            transport,
        }
    }
}

#[async_trait]
impl AudioGateway for AsrGateway {
    async fn transcribe(&self, audio: &[u8]) -> Result<AsrTranscript> {
        // 步 0：红线 1 —— **协议必须显式**。ASR 只承载 DashScope 原生族：
        // `input_audio.data` + `parameters.format` 这套报文在兼容族的
        // `/chat/completions` 上是另一套形状（实测同报文打过去只回 400 空体）。
        // 配错协议不是「可以试一下」的软错，必须在发出任何字节之前判死。
        let protocol = resolve_protocol(&self.provider, ModelCapability::Asr, "ASR")?;
        if protocol != AudioProtocol::DashScopeNative {
            return Err(protocol_mismatch(
                "ASR",
                protocol,
                AudioProtocol::DashScopeNative,
            ));
        }

        // 步 1：红线 3 —— base_url 必填，失败在此刻返回，transport 一次都不会被调用。
        let base_url = resolve_base_url(&self.provider, "ASR")?;

        // 步 2：纯函数组报文
        let body = encode_asr_request(&self.provider, audio);

        // 步 3：唯一 IO 点（带预算守卫）
        let request = AudioHttpRequest {
            method: "POST",
            url: format!("{base_url}{ASR_PATH}"),
            headers: build_headers(&self.provider),
            body: AudioHttpBody::Json(body),
        };
        let response = send_with_timeout(
            self.transport.as_ref(),
            request,
            resolve_timeout(&self.provider),
            "识别",
        )
        .await?;

        // 步 4：状态码判定（O4）
        ensure_success_status(&response, "识别")?;

        // 步 5：解码（O5）
        decode_asr_response(&response.body)
    }

    async fn synthesize(&self, _text: &str) -> Result<Vec<AudioChunk>> {
        // 反向能力：在触达 transport 之前返回（否则会拿 ASR 的 base_url 去打 TTS 端点，
        // 或者拿没有 voice 的 config 去合成——两种都是「静默打错地方」）。
        Err(unsupported_direction("AsrGateway", "synthesize"))
    }
}
