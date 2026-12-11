//! TTS 出站实现：`TtsGateway`（组合 transport + codec）
//!
//! 一次 `synthesize` 的分步：
//!
//! 1. **空文本早退**：`text.trim().is_empty()` → `Ok(vec![])`，**零请求**（判据 O8）
//! 2. **校验协议**（红线 1）：TTS 只承载 DashScope 原生族，配错在发字节前判死
//! 3. **校验 `base_url`** 非空（红线 3）→ 失败即返回，**零请求**
//! 4. 组报文：`codec::encode_tts_request`（`voice` 缺失在这里就 `ConfigInvalid`，判据 O7）
//! 5. 发送：`AudioTransport::send`（唯一 IO 点，带预算守卫）
//! 6. 判状态码：非 2xx → `Err` 且带 status（判据 O4）
//! 7. 解码 + **按流序重编 `seq`**：`codec::decode_tts_chunk` 是纯函数、不持跨调用状态，
//!    它给的 `seq` 恒为 0 占位；真实序号必须由本层按流序赋值，否则前端播放队列
//!    拿到的全是 `seq=0`（队列排序断言会当场红，但线上表现为「音频块乱序」）。
//!
//! `transcribe` 在本实例上返回 `UnsupportedOperation`，语义见 `mod.rs`。
//!
//! # 只做流式 `output.audio.data` 分支
//!
//! 整段 `output.audio.url` 分支**不做**：AMan 明确要推流，整段 URL 没有消费方
//! （设计 §八.6）。这句写在这里是为了防止下一个人「顺手兼容一下」。

use super::{
    AudioGateway, AudioHttpBody, AudioHttpRequest, AudioTransport, build_tts_headers,
    ensure_success_status, kind_error, protocol_mismatch, resolve_base_url, resolve_protocol,
    resolve_timeout, send_with_timeout, unsupported_direction,
};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::adapter::audio::{
    AsrTranscript, AudioChunk, TTS_PATH, decode_tts_chunk, encode_tts_request,
};
use async_trait::async_trait;
use common::enums::{AudioProtocol, ModelCapability};
use common::error::{ErrorCode, Result};
use serde_json::Value;
use std::sync::Arc;

/// TTS gateway：持有 provider 配置 + 一个 transport（真实现或替身）
#[derive(Debug, Clone)]
pub struct TtsGateway {
    provider: ModelProviderPo,
    transport: Arc<dyn AudioTransport>,
}

impl TtsGateway {
    /// 构造
    pub fn new(provider: ModelProviderPo, transport: Arc<dyn AudioTransport>) -> Self {
        Self {
            provider,
            transport,
        }
    }
}

#[async_trait]
impl AudioGateway for TtsGateway {
    async fn transcribe(&self, _audio: &[u8]) -> Result<AsrTranscript> {
        Err(unsupported_direction("TtsGateway", "transcribe"))
    }

    async fn synthesize(&self, text: &str) -> Result<Vec<AudioChunk>> {
        // 步 1：判据 O8 —— 空 speech 不调 TTS。
        // 必须是 Ok(空) 而不是 Err：调用方（V4）在「这一轮没有说话内容」时不应收到错误，
        // 否则会把它当异常上报，日志里每条无语音回复都留一条假告警。
        if text.trim().is_empty() {
            return Ok(Vec::new());
        }

        // 步 2：红线 1 —— 协议必须显式且必须是原生族（同 ASR 的理由）
        let protocol = resolve_protocol(&self.provider, ModelCapability::Tts, "TTS")?;
        if protocol != AudioProtocol::DashScopeNative {
            return Err(protocol_mismatch(
                "TTS",
                protocol,
                AudioProtocol::DashScopeNative,
            ));
        }

        // 步 3：红线 3
        let base_url = resolve_base_url(&self.provider, "TTS")?;

        // 步 4：判据 O7 —— voice 缺失在此处即 ConfigInvalid，一个字节都不发。
        let body = encode_tts_request(&self.provider, text)?;

        // 步 5：唯一 IO 点（带预算守卫）
        let request = AudioHttpRequest {
            method: "POST",
            url: format!("{base_url}{TTS_PATH}"),
            // TTS 必须显式声明 SSE：不带流式开关时下游只回 `output.audio.url`
            // （OSS 预签名链接），`output.audio.data` 为空串，解码结果 0 块音频。
            headers: build_tts_headers(&self.provider),
            body: AudioHttpBody::Json(body),
        };
        let response = send_with_timeout(
            self.transport.as_ref(),
            request,
            resolve_timeout(&self.provider),
            "合成",
        )
        .await?;

        // 步 6：状态码判定（O4）
        ensure_success_status(&response, "合成")?;

        // 步 7：解码 + 按流序重编 seq
        let mut carry: Vec<u8> = Vec::new();
        let mut chunks = decode_tts_chunk(&response.body, &mut carry)?;

        // 尾部残帧：响应已完整结束却留下半行 ⇒ 流被截断。静默丢弃会让前端「少一段音频
        // 但没有任何错误」，故显式报错（与 codec 内「坏帧不猜」同一纪律）。
        let residual = String::from_utf8_lossy(&carry).trim().to_string();
        if !residual.is_empty() {
            let mut error = kind_error(
                "truncated_stream",
                ErrorCode::ThirdPartyError,
                "TTS 流式响应在完整响应结束时仍残留未完成的帧".to_string(),
            );
            if let Some(field) = error.field.as_mut() {
                field.insert("residual".to_string(), Value::String(residual));
            }
            return Err(error);
        }

        for (index, chunk) in chunks.iter_mut().enumerate() {
            // 这里用的是 `Result::unwrap_or`（**不 panic**），不是 `Option::unwrap()`。
            // P-06 禁的是后者；clippy `manual_unwrap_or` 也要求写成前者。
            // 一帧一个 seq，帧数超过 u32 上限在这个协议里不可能出现，超了退化成饱和值。
            chunk.seq = u32::try_from(index).unwrap_or(u32::MAX);
        }
        Ok(chunks)
    }
}
