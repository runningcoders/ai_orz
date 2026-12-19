//! 感官领域门面：耳朵 / 嘴巴的统一调用入口
//!
//! # 定位（对称大脑）
//!
//! 大脑的调用形态是 `domain.brain_dal().think(ctx, &brain, ...)`——业务逻辑只认
//! DAL 的统一方法，不自己 new DAO。耳朵 / 嘴巴对齐同一形态：
//!
//! - dal 层 `SensesDal` 负责装配（`wake_senses` / `wake_default_senses`）+
//!   统一调用（`transcribe` / `synthesize` / `ear_dao` / `mouth_dao`）
//! - **本模块**是 domain 门面：handler / producer 调这里的函数，它们内部走
//!   `senses::dal()`（对称 `brain::dal()` 在 domain 层的用法），把「取器官 + 现场
//!   造 DAO」彻底挡在调用点之外。
//!
//! # 调用点的两种形态
//!
//! 1. **只有 `agent_id`**（HTTP handler 无 Agent 实体）→ [`ear_for`] / [`mouth_for`] /
//!    [`transcribe_for`]：内部 `get_agent` → `wake_senses` → 取对应器官。
//!    `agent_id` 为空（无上下文的控制面调用）走 `wake_default_senses` 取全局默认。
//! 2. 已持有装配结果的 `&Senses` 时可直接调 `senses::dal()` 的统一调用方法（测试用）。
//!
//! ⚠️ 不把 `Senses` 挂到 `Agent` 字段上：感官装配按请求现场完成（配置变更下一次
//! 请求即生效），避免「唤醒时装配一次、运行期永不刷新」的两套装配路径。

use crate::models::senses::Senses;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::{AsrTranscript, AudioChunk};
use crate::service::dal::agent::dal as agent_dal;
use crate::service::dal::senses::dal as senses_dal;
use crate::service::dao::audio::{AsrDao, TtsDao};
use common::error::{Error, ErrorCode, Result};
use std::sync::Arc;

/// 耳朵装配结果：能力句柄 + 选中的 provider 元信息（handler 诊断回显用）
#[derive(Clone)]
pub struct EarAssembly {
    pub dao: Arc<dyn AsrDao>,
    pub provider_id: String,
    pub model_name: String,
}

/// 按 agent_id 取耳朵：get_agent → wake_senses → ear DAO（统一入口，对称大脑）
pub async fn ear_for(ctx: RequestContext, agent_id: &str) -> Result<EarAssembly> {
    let senses = wake_senses_for(ctx, agent_id).await?;
    let dao = senses_dal().ear_dao(&senses)?;
    let (provider_id, model_name) = senses
        .ear()
        .map(|p| (p.id.clone(), p.model_name.clone()))
        .unwrap_or_default();
    Ok(EarAssembly {
        dao,
        provider_id,
        model_name,
    })
}

/// 按 agent_id 取嘴巴：get_agent → wake_senses → mouth DAO（对称大脑）
pub async fn mouth_for(ctx: RequestContext, agent_id: &str) -> Result<Arc<dyn TtsDao>> {
    let senses = wake_senses_for(ctx, agent_id).await?;
    senses_dal().mouth_dao(&senses)
}

/// 按 agent_id 装配耳朵并转写（器官工具用，对称 [`synthesize_for`]）
///
/// 内部 get_agent → wake_senses → senses_dal.transcribe，调用点只需 agent_id + 字节。
pub async fn transcribe_for(
    ctx: RequestContext,
    agent_id: &str,
    audio: &[u8],
) -> Result<AsrTranscript> {
    let senses = wake_senses_for(ctx.clone(), agent_id).await?;
    senses_dal().transcribe(ctx, &senses, audio).await
}

/// 按 agent_id 装配嘴巴并合成完整音频字节（器官工具用，对称 [`transcribe_for`]）
///
/// 调用点只需 agent_id + 文本，不接触 DAO、不自行处理流块；`voice/speak_text` 工具
/// 因此与 `voice/listen_audio` 一样只依赖 domain 门面。流式播放场景仍直接用
/// [`mouth_for`] 拿 DAO 逐块消费，二者各有入口不互相拼凑。
pub async fn synthesize_for(ctx: RequestContext, agent_id: &str, text: &str) -> Result<Vec<u8>> {
    let mouth = mouth_for(ctx.clone(), agent_id).await?;
    let chunks = mouth.synthesize(ctx.clone(), text).await?;
    Ok(concat_audio_chunks(chunks))
}

/// 聚合 TTS 块为完整音频字节：终结帧只作结束标志（`bytes` 为空），不并入音频
fn concat_audio_chunks(chunks: Vec<AudioChunk>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for chunk in chunks {
        if !chunk.last {
            bytes.extend_from_slice(&chunk.bytes);
        }
    }
    bytes
}

/// get_agent → wake_senses（装配 Senses 的 domain 编排，对称 wake_agent_brain）
///
/// `agent_id` 为空（无上下文的控制面调用）⇒ `wake_default_senses`（全局默认器官）；
/// 非空则加载 Agent 实体走 `wake_senses`（绑定优先，失效回落默认）。
async fn wake_senses_for(ctx: RequestContext, agent_id: &str) -> Result<Senses> {
    let agent_id = agent_id.trim();
    if agent_id.is_empty() {
        return senses_dal().wake_default_senses(ctx).await;
    }
    let agent_po = agent_dal()
        .find_by_id(ctx.clone(), agent_id)
        .await?
        .map(|a| a.po)
        .ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                format!("Agent {} 不存在，无法装配感官", agent_id),
            )
        })?;
    senses_dal().wake_senses(ctx, &agent_po).await
}

#[cfg(test)]
mod senses_tests {
    use super::*;

    #[test]
    fn no_organs_yields_empty_meta() {
        // 无 provider 时 meta 提取安全返回空串（ear_for 组装诊断信息的降级路径）
        let senses = Senses::default();
        let (id, name) = senses
            .ear()
            .map(|p| (p.id.clone(), p.model_name.clone()))
            .unwrap_or_default();
        assert!(id.is_empty());
        assert!(name.is_empty());
    }

    #[test]
    fn synthesize_concat_skips_terminal_frame() {
        let chunks = vec![
            AudioChunk {
                bytes: vec![1, 2],
                seq: 0,
                last: false,
            },
            AudioChunk {
                bytes: vec![3],
                seq: 1,
                last: false,
            },
            AudioChunk {
                bytes: vec![],
                seq: 2,
                last: true,
            },
        ];
        assert_eq!(concat_audio_chunks(chunks), vec![1, 2, 3]);
    }
}
