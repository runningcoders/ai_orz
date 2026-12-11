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
    // 耳朵与嘴巴是两条独立能力 trait，但当前 provider 集合一致；
    // 锁死这张表，避免将来某厂商只加了一半能力而无人察觉。
    for pt in [
        ProviderType::OpenAI,
        ProviderType::DeepSeek,
        ProviderType::Qwen,
        ProviderType::Doubao,
        ProviderType::Ollama,
        ProviderType::Custom,
    ] {
        assert!(asr_provider(pt).is_some(), "{pt:?} 应有耳朵实现");
        assert!(tts_provider(pt).is_some(), "{pt:?} 应有嘴巴实现");
    }
}
