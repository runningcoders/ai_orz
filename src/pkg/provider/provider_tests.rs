//! Provider 能力矩阵单测：锁死「能力集合由 provider struct 的 impl 表达」这一契约。
//!
//! 关键回归点：Jev 不能具备对话/向量能力（旧 cortex 对它 panic）、FastEmbed 不声明
//! 远程向量协议（旧 TODO 静默 fallback 到 openai_compatible）——两类错配必须在分发层
//! 返回 None，由 DAO 入口自检转成明确的 Unsupported。

use super::*;

#[test]
fn jev_has_only_decision_capability() {
    // Jev 是纯 System One 决策模型：只有决策能力
    assert!(decision_provider(ProviderType::Jev).is_some());
    assert!(chat_provider(ProviderType::Jev, false).is_none());
    assert!(chat_provider(ProviderType::Jev, true).is_none());
    assert!(embedding_provider(ProviderType::Jev).is_none());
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
    // FastEmbed 是本地引擎：本地能力表声明了 Embedding，但**不在**远程协议分发表里
    // （旧形态是静默 fallback 到 openai_compatible，拿空 base_url 走 HTTP）。
    // 两条同时成立才正确：「可配置」靠本地能力表，「没有协议」靠分发表返回 None。
    assert!(
        supports_capability(ProviderType::FastEmbed, ModelCapability::Embedding),
        "本地引擎能力表必须声明 FastEmbed × Embedding"
    );
    assert!(
        embedding_provider(ProviderType::FastEmbed).is_none(),
        "本地厂商不得出现在远程向量协议分发表里"
    );
    assert_eq!(
        supported_capabilities(ProviderType::DoubaoVision),
        vec![ModelCapability::Embedding],
        "DoubaoVision 只有多模态向量能力"
    );
}

#[test]
fn local_capabilities_are_not_in_dispatch_tables() {
    // 本地能力表只允许收「无 HTTP transport」的厂商：走 HTTP 的厂商若声明本地能力，
    // 就是绕过了协议分发表——那会让「配得上」与「发得出去」再一次各说一套。
    for (pt, cap) in LOCAL_CAPABILITIES.iter().copied() {
        assert!(
            !requires_http_transport(pt),
            "{pt:?} 走 HTTP，本地能力表只收纯本地厂商"
        );
        assert!(
            is_local_capability(pt, cap),
            "{pt:?} × {cap} 必须可从本地能力表查到"
        );
    }
    // 反向：本地厂商的每条能力都必须能被 supports_capability 观察到（不能只在表里躺着）
    for pt in ALL_PROVIDER_TYPES.iter().copied() {
        if requires_http_transport(pt) {
            continue;
        }
        for (local_pt, cap) in LOCAL_CAPABILITIES.iter().copied() {
            if local_pt == pt {
                assert!(supports_capability(pt, cap));
            }
        }
    }
}
