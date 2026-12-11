//! 真实端点联调（`#[ignore]`，仅手动跑）：验证「协议显式 + ASR 报文带 format」
//! 这一对改动在**真实下游**上确实拿到转写，而不是只在我方替身上绿。
//!
//! 为什么本文件必须存在：V1~V5 的教训是「判据全绿 ≠ 能力可用」——既有断言全部
//! 断言我方报文形状，没有一条把真实响应反推回代码。本文件就是那条缺失的断言，
//! 只不过它不进 CI（需要真实凭据与网络）。
//!
//! 运行方式（凭据从运行库读取，不入仓）：
//! ```bash
//! cargo test --test voice_protocol_live_test -- --ignored --nocapture
//! ```
//! 判据（红线 4：HTTP 200 不是通过判据）：
//! - ASR：转写文本**非空**且与源音频语义一致（本用例用上一轮真实 TTS 产物）
//! - TTS：拿到**非空音频字节**且含终结帧

use ::common::enums::{ModelCapability, ProviderType};
use ai_orz::models::model_provider::ModelProviderPo;
use ai_orz::pkg::RequestContext;
use ai_orz::pkg::provider::audio_transport::ReqwestAudioTransport;
use ai_orz::service::dao::audio::{AsrDao, AsrDaoImpl};
use std::sync::Arc;
use std::time::Duration;

const DB: &str = "/Users/aman/.ai_orz/data/ai_orz.db";
const ASR_PROVIDER_ID: &str = "prov_01a2626c029b7c21bac53d921086e489";
/// 上一轮真实 TTS 产物（真人语音，含中文句子）：用它做 ASR 输入，
/// 才能验证「转写被下游正确理解」，而不是「下游没报错」。
const REAL_SPEECH_MP3: &str = "/Users/aman/.ai_orz/data/users/BKL52KLBU3KZJYFK/shared/projects/prj_01a25bd4cc1775e28e324543d421a79d/workspace/voice-e2e-evidence/tts-real-output-longanhuan_v3.6.mp3";

fn load_provider(id: &str) -> ModelProviderPo {
    let out = std::process::Command::new("sqlite3")
        .args([
            "-json",
            DB,
            &format!(
                "SELECT id,name,provider_type,capability,model_name,api_key,base_url,description,config,status,created_at,updated_at,created_by,modified_by FROM model_providers WHERE id='{id}';"
            ),
        ])
        .output()
        .expect("sqlite3 可执行");
    let text = String::from_utf8(out.stdout).expect("utf8");
    let mut v: serde_json::Value = serde_json::from_str(&text).expect("json");
    let row = v.as_array_mut().expect("array").pop().expect("row");
    let s = |k: &str| {
        row.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string()
    };

    let mut po = ModelProviderPo::new(
        s("name"),
        ProviderType::from_i32(
            row.get("provider_type")
                .and_then(|x| x.as_i64())
                .unwrap_or(2) as i32,
        ),
        ModelCapability::from_i32(
            row.get("capability").and_then(|x| x.as_i64()).unwrap_or(3) as i32
        ),
        s("model_name"),
        s("api_key"),
        Some(s("base_url")),
        None,
        "live-test".to_string(),
    );
    po.config = s("config");
    po
}

/// ASR 真实转写：判据是**文本非空且语义对得上**，不是状态码。
#[tokio::test]
#[ignore = "真实端点：需要真实凭据与网络，手动跑"]
async fn asr_transcribes_real_human_speech_through_gateway() {
    let audio = std::fs::read(REAL_SPEECH_MP3).expect("真实 TTS 产物必须存在");
    assert!(!audio.is_empty(), "源音频不得为空");

    let po = load_provider(ASR_PROVIDER_ID);
    assert_eq!(
        po.capability,
        ModelCapability::Asr,
        "夹具必须是耳朵那条 provider"
    );

    let transport =
        ReqwestAudioTransport::new(Duration::from_secs(60)).expect("构造真实 transport");
    let gateway = AsrDaoImpl::new(po, Arc::new(transport));
    let transcript = gateway
        .transcribe(RequestContext::new(None, None), &audio)
        .await
        .expect("真实转写必须成功");

    println!("=== ASR 真实转写 ===\n{}", transcript.text);
    println!("=== 分句 ===\n{:?}", transcript.sentences);

    assert!(
        !transcript.text.trim().is_empty(),
        "红线 4：转写文本非空才算通过（HTTP 200 不算）"
    );
    // 源音频内容（上一轮 TTS 合成的原句）：「我先去把那份文档翻出来，看看有没有流式档。」
    // 只断言关键词，避免把 ASR 的同音字误差（实测出现过「流式档」→「刘士党」）当成失败
    assert!(
        transcript.text.contains("文档") || transcript.text.contains("翻出来"),
        "转写必须语义对得上源音频，实际：{}",
        transcript.text
    );
    assert!(
        !transcript.sentences.is_empty(),
        "真实响应是对象形态的 sentence，必须被收进 sentences（否则按句播报会退化）"
    );
}
