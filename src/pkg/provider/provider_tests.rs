//! Provider 能力矩阵单测：锁死「能力集合由 provider struct 的 impl 表达」这一契约。
//!
//! 关键回归点：Jev 不能具备对话/向量能力（旧 cortex 对它 panic）、FastEmbed 不声明
//! 远程向量协议（旧 TODO 静默 fallback 到 openai_compatible）——两类错配必须在分发层
//! 返回 None，由 DAO 入口自检转成明确的 Unsupported。
//!
//! 另一半：**同一套协议可以被多家厂商复用**（Jev / Qwen 同打 System One `/systemone`），
//! 能力清单必须按协议给足，否则「库里配好了却选不中」。

use super::*;

#[test]
fn jev_has_only_decision_capability() {
    // Jev 是纯 System One 决策模型：只有决策能力
    assert!(decision_provider(ProviderType::Jev).is_some());
    assert!(chat_provider(ProviderType::Jev, false).is_none());
    assert!(chat_provider(ProviderType::Jev, true).is_none());
    assert!(embedding_provider(ProviderType::Jev).is_none());
}

/// Qwen 与 Jev 共用 System One 协议 ⇒ 决策能力必须成立
///
/// 这条守的是「按协议给能力，不按厂商白名单」：曾只登记 Jev，于是库里已配好的
/// Qwen 决策模型在矩阵里没有决策能力——创建表单不列出、`get_default_cerebellum_provider`
/// 的协议自检把它静默筛掉（配了永远选不中），而详情页下拉却早列了 Qwen。
#[test]
fn qwen_shares_systemone_decision_protocol() {
    assert!(
        decision_provider(ProviderType::Qwen).is_some(),
        "Qwen 打 /systemone，决策能力必须成立"
    );
    assert_eq!(
        decision_provider(ProviderType::Qwen).map(|p| p.protocol_tag()),
        decision_provider(ProviderType::Jev).map(|p| p.protocol_tag()),
        "两家必须是同一套协议，不许各写一份实现"
    );
    assert_eq!(
        supported_capabilities(ProviderType::Qwen),
        vec![
            ModelCapability::Agent,
            ModelCapability::Embedding,
            ModelCapability::Decision,
            ModelCapability::Asr,
            ModelCapability::Tts,
        ],
        "Qwen 是唯一五能力齐备的厂商；少一格就意味着某条链路在库里能配、运行时 Unsupported"
    );
}

#[test]
fn fastembed_declares_no_remote_embedding_protocol() {
    // FastEmbed 本地引擎不实现远程 EmbeddingProvider；分发返回 None 让 DAO 自检，
    // 不再静默 fallback 到 openai_compatible（那是旧 TODO 的反例）。
    assert!(embedding_provider(ProviderType::FastEmbed).is_none());
    assert!(chat_provider(ProviderType::FastEmbed, false).is_none());
}

#[test]
fn doubao_vision_only_has_embedding() {
    assert!(embedding_provider(ProviderType::DoubaoVision).is_some());
    assert!(chat_provider(ProviderType::DoubaoVision, false).is_none());
    assert!(decision_provider(ProviderType::DoubaoVision).is_none());
}

#[test]
fn responses_flavor_switches_chat_provider_for_all_chat_vendors() {
    for pt in [
        ProviderType::OpenAI,
        ProviderType::DeepSeek,
        ProviderType::Qwen,
        ProviderType::Doubao,
        ProviderType::Ollama,
        ProviderType::Custom,
    ] {
        let normal = chat_provider(pt, false).expect("chat vendor must have provider");
        let responses = chat_provider(pt, true).expect("responses flavor must have provider");
        assert_eq!(normal.protocol_tag(), "openai_chat_completions");
        assert_eq!(responses.protocol_tag(), "openai_responses");
    }
}

#[test]
fn doubao_vision_embedding_uses_multimodal_protocol() {
    let p = embedding_provider(ProviderType::DoubaoVision).unwrap();
    assert_eq!(p.protocol_tag(), "doubao_multimodal_embeddings");
    let standard = embedding_provider(ProviderType::Doubao).unwrap();
    assert_eq!(standard.protocol_tag(), "openai_embeddings");
}

#[test]
fn decision_only_available_for_jev() {
    for pt in [
        ProviderType::OpenAI,
        ProviderType::DeepSeek,
        ProviderType::Doubao,
        ProviderType::FastEmbed,
        ProviderType::DoubaoVision,
    ] {
        assert!(decision_provider(pt).is_none(), "{pt:?} 不应有决策实现");
    }
}

#[test]
fn dashscope_has_both_audio_capabilities() {
    // DashScopeProvider 空 impl 继承原生 ASR/TTS 默认方法，两种语音能力都具备。
    let asr = asr_provider(ProviderType::Qwen).expect("Qwen 应有耳朵协议实现");
    let tts = tts_provider(ProviderType::Qwen).expect("Qwen 应有嘴巴协议实现");
    assert_eq!(asr.protocol_tag(), "dashscope_native_asr");
    assert_eq!(tts.protocol_tag(), "dashscope_native_tts");
}

#[test]
fn local_vendors_have_no_audio_protocol() {
    // FastEmbed / Jev 是纯本地向量与纯决策模型，不承载语音能力；
    // DoubaoVision 是纯多模态向量，也不具备 ASR/TTS——能力集由分发层表达。
    for pt in [
        ProviderType::FastEmbed,
        ProviderType::Jev,
        ProviderType::DoubaoVision,
    ] {
        assert!(asr_provider(pt).is_none(), "{pt:?} 不应有耳朵实现");
        assert!(tts_provider(pt).is_none(), "{pt:?} 不应有嘴巴实现");
    }
}

#[test]
fn audio_capabilities_share_the_same_dispatch_table() {
    // 耳朵与嘴巴是两条独立能力 trait，但**当前**只有 DashScope 原生族一个实现
    // （Qwen，见 pkg::provider::audio）。这张表即能力矩阵里 Asr/Tts 两列；
    // 将来某厂商只加了一半能力时，本测试会立刻发现。
    assert!(asr_provider(ProviderType::Qwen).is_some());
    assert!(tts_provider(ProviderType::Qwen).is_some());
    for pt in [
        ProviderType::OpenAI,
        ProviderType::DeepSeek,
        ProviderType::Doubao,
        ProviderType::Ollama,
        ProviderType::Custom,
        ProviderType::FastEmbed,
        ProviderType::DoubaoVision,
        ProviderType::Jev,
    ] {
        assert!(
            asr_provider(pt).is_none() && tts_provider(pt).is_none(),
            "{pt:?} 尚无语音协议实现，不得声称具备该能力"
        );
    }
}

#[test]
fn capability_matrix_comes_from_dispatch_tables() {
    // 矩阵不是另写的表：任一格必须与对应能力的协议分发表一致。
    for pt in ALL_PROVIDER_TYPES.iter().copied() {
        for cap in ALL_CAPABILITIES.iter().copied() {
            assert_eq!(
                supports_capability(pt, cap),
                supported_capabilities(pt).contains(&cap),
                "{pt:?} × {cap} 矩阵与支持列表必须一致"
            );
        }
    }
    // 抽样锁死几个关键结论，避免分发表被误改而矩阵静默跟着变。
    assert!(supports_capability(
        ProviderType::Qwen,
        ModelCapability::Asr
    ));
    assert!(!supports_capability(
        ProviderType::OpenAI,
        ModelCapability::Asr
    ));
    assert!(supports_capability(
        ProviderType::Jev,
        ModelCapability::Decision
    ));
    assert!(!supports_capability(
        ProviderType::Jev,
        ModelCapability::Agent
    ));
    // FastEmbed 是本地引擎：本地实现（P1）尚未接入，矩阵必须**如实判为无能力**。
    // 旧形态用一张「本地能力表」把「已声明」当成「已实现」，于是创建放行、运行时
    // Unsupported，而引导页还把 FastEmbed 当默认向量模型——本条锁死那个回归。
    assert!(
        !supports_capability(ProviderType::FastEmbed, ModelCapability::Embedding),
        "本地实现接入前，FastEmbed 不得声明具备 Embedding 能力"
    );
    assert!(
        embedding_provider(ProviderType::FastEmbed).is_none(),
        "本地厂商不得出现在远程向量协议分发表里"
    );
    assert!(
        supported_capabilities(ProviderType::FastEmbed).is_empty(),
        "无任何已接入实现的厂商，能力清单必须为空"
    );
    assert_eq!(
        supported_capabilities(ProviderType::DoubaoVision),
        vec![ModelCapability::Embedding],
        "DoubaoVision 只有多模态向量能力"
    );
}

/// 没有已接入实现的厂商不得「可配置」——这是「能配 = 能跑」的唯一判据
///
/// 反事实：若哪天为了保留 UI 选项而在矩阵里放行一个未实现的组合，
/// 本测试会立刻失败，而不是等用户在运行时撞 Unsupported。
#[test]
fn every_claimed_capability_has_a_dispatch_implementation() {
    for pt in ALL_PROVIDER_TYPES.iter().copied() {
        for cap in supported_capabilities(pt) {
            let implemented = match cap {
                ModelCapability::Agent => chat_provider(pt, false).is_some(),
                ModelCapability::Embedding => embedding_provider(pt).is_some(),
                ModelCapability::Decision => decision_provider(pt).is_some(),
                ModelCapability::Asr => asr_provider(pt).is_some(),
                ModelCapability::Tts => tts_provider(pt).is_some(),
            };
            assert!(
                implemented,
                "{pt:?} × {cap:?} 被矩阵声称具备，但分发表里没有实现"
            );
        }
    }
}
