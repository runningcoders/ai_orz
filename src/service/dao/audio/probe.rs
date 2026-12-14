//! 语音连通性探测（耳朵 / 嘴巴）——**结论型**入口
//!
//! # 为什么探测放在 DAO 而不是 Domain
//!
//! 「这条语音配置能不能用」是业务问题，但回答它需要三样协议层知识：
//! 1. 构造出站客户端（`ReqwestAudioTransport` + 超时取值）；
//! 2. 一段可被下游接受的音频样本（ASR 需要真实字节，不能空数组）；
//! 3. 辨别「下游明确回了空转写」（协议、鉴权、模型路由全对，只是样本没内容）
//!    与「鉴权失败 / 报文不合法 / 网络不可达」——前者是**预期**，后者才是故障。
//!
//! 这三样都是协议事实。放在 Domain 会让域层持有 HTTP 基建、并依赖协议层错误里
//! 的 `kind` 判别字段（`empty_text` 是报文层口径，换厂商就会变）。所以：Domain 只
//! 拿 [`TtsProbe`] / [`AsrProbe`] 两个结论，措辞与阈值留在域层。
//!
//! 判据沿用语音方案：**不看 HTTP 200，看有效载荷**——TTS 在未开流式开关时正是
//! 「200 + `output.audio.data` 空串」，只看状态码会把坏配置判成健康。

use super::{AsrDao, AsrDaoImpl, TtsDao, TtsDaoImpl};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::provider::audio::resolve_timeout;
use crate::pkg::provider::audio_transport::{AudioTransport, ReqwestAudioTransport};
use common::error::{Error, ErrorCode, Result};
use std::sync::Arc;

/// TTS 探测结论（合成成功后的有效载荷事实）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtsProbe {
    /// 音频块数
    pub chunks: usize,
    /// 音频总字节数（> 0 才算真的出声）
    pub bytes: usize,
    /// 实际生效的音色（`config.voice`，未配置为空串）
    pub voice: String,
    /// 实际请求的模型名
    pub model_name: String,
}

/// ASR 探测结论
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsrProbe {
    /// 转写出了文本
    Transcribed {
        /// 文本字符数（中文按字符算，不按字节）
        chars: usize,
    },
    /// 链路可达且协议正确，但样本没有可识别内容（静音音频的正常结果）
    ///
    /// 与 `Err` 的区别是「配置对不对」：本变体证明请求被下游正确理解。
    ReachableButEmpty,
}

/// 探测嘴巴能不能出声：真合成一句话
///
/// 空文本不发请求（协议层 O8），故这里兜一个默认文本——调用方给空串并不代表
/// 「想测空文本」，而是「用默认话术试一下」。
pub async fn probe_tts(
    ctx: RequestContext,
    provider: &ModelProviderPo,
    text: &str,
) -> Result<TtsProbe> {
    let transport = build_transport(provider)?;
    let text = if text.trim().is_empty() {
        "你好"
    } else {
        text
    };
    probe_tts_with(&ctx, transport, provider, text).await
}

/// 探测耳朵能不能听：真转写一段 1 秒静音 WAV
pub async fn probe_asr(ctx: RequestContext, provider: &ModelProviderPo) -> Result<AsrProbe> {
    let transport = build_transport(provider)?;
    probe_asr_with(&ctx, transport, provider).await
}

/// 协议层错误里「下游明确回了空转写」的判别值（由 `pkg/adapter/audio` 的 codec 产出）
///
/// **只在本模块出现**：域层不该知道报文层用什么字段名表达这件事。换协议族时
/// 只要改这一处（或因协议改判别口径），上层零改动。
const EMPTY_TRANSCRIPT_KIND: &str = "empty_text";

fn build_transport(provider: &ModelProviderPo) -> Result<Arc<dyn AudioTransport>> {
    let transport = ReqwestAudioTransport::new(resolve_timeout(provider))?;
    Ok(Arc::new(transport))
}

/// 注入 transport 的 TTS 探测（测试用计数替身证明「发了 / 没发」）
pub(crate) async fn probe_tts_with(
    ctx: &RequestContext,
    transport: Arc<dyn AudioTransport>,
    provider: &ModelProviderPo,
    text: &str,
) -> Result<TtsProbe> {
    let gateway = TtsDaoImpl::new(provider.clone(), transport);
    let chunks = gateway.synthesize(ctx.clone(), text).await?;
    let bytes: usize = chunks.iter().map(|chunk| chunk.bytes.len()).sum();
    let voice = provider.config().voice.unwrap_or_default();
    if bytes == 0 {
        // 「HTTP 成功但零字节」是最典型的**配置正确性**故障：报文对了、鉴权对了，
        // 只是 voice 与模型版本不匹配（或没带流式开关）。报错必须指向这一点。
        log_warn!(
            ctx,
            "audio_probe_tts",
            "TTS synthesized but payload is empty: provider_id={} voice={:?} model={}",
            provider.id,
            voice,
            provider.model_name
        );
        return Err(Error::new(
            ErrorCode::ThirdPartyError,
            format!(
                "TTS 合成返回 0 字节音频（HTTP 成功但无音频载荷）。\
                 最常见原因：config.voice 为空或音色与模型版本不匹配。当前 voice={voice:?}"
            ),
        ));
    }
    Ok(TtsProbe {
        chunks: chunks.len(),
        bytes,
        voice,
        model_name: provider.model_name.clone(),
    })
}

/// 注入 transport 的 ASR 探测
pub(crate) async fn probe_asr_with(
    ctx: &RequestContext,
    transport: Arc<dyn AudioTransport>,
    provider: &ModelProviderPo,
) -> Result<AsrProbe> {
    let gateway = AsrDaoImpl::new(provider.clone(), transport);
    match gateway
        .transcribe(ctx.clone(), &build_silent_wav_1s())
        .await
    {
        Ok(transcript) => Ok(AsrProbe::Transcribed {
            chars: transcript.text.chars().count(),
        }),
        Err(error) if is_empty_transcript(&error) => {
            log_info!(
                ctx,
                "audio_probe_asr",
                "ASR reachable with silent sample (expected empty transcript): provider_id={} model={}",
                provider.id,
                provider.model_name
            );
            Ok(AsrProbe::ReachableButEmpty)
        }
        Err(error) => Err(error),
    }
}

fn is_empty_transcript(error: &Error) -> bool {
    error
        .field
        .as_ref()
        .and_then(|field| field.get("kind"))
        .and_then(|kind| kind.as_str())
        == Some(EMPTY_TRANSCRIPT_KIND)
}

/// 生成 1 秒 16kHz / 16bit / 单声道静音 WAV（含 44 字节标准头）
///
/// 为什么自带音频而不是让用户上传：连通性测试要能一键跑。静音足以走通
/// 「编码 → 上行 → 解码」全链路，且长度可忽略。
fn build_silent_wav_1s() -> Vec<u8> {
    const SAMPLE_RATE: u32 = 16_000;
    const CHANNELS: u16 = 1;
    const BITS: u16 = 16;
    let data_len = SAMPLE_RATE * u32::from(CHANNELS) * u32::from(BITS) / 8;

    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk 大小
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&CHANNELS.to_le_bytes());
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    let byte_rate = SAMPLE_RATE * u32::from(CHANNELS) * u32::from(BITS) / 8;
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&(CHANNELS * BITS / 8).to_le_bytes()); // block align
    wav.extend_from_slice(&BITS.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.resize(44 + data_len as usize, 0);
    wav
}
