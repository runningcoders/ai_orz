//! 聊天输入区「语音消息」录制（录制 → 自动上传附件 → 留在待发送列表）
//!
//! 与通话上行分片（`components::voice::runtime::MicCapture`）不同：这里录的是
//! 一整条语音消息。录完经普通附件上传接口上传，push 进 `pending_attachments`，
//! 由用户点「发送」送出。
//!
//! # 语音消息特化（参考微信）
//! - **一条语音消息只能有一个语音附件**：待发送列表里语音附件独占（不允许与
//!   普通附件并存；录音时其他附件入口被输入区拦截），发送时前端带
//!   `voice_message=true`，后端按 `MessageType::Audio` 落库并再次校验「恰好
//!   一个音频附件」；
//! - **最长 60 秒**：录到上限自动停止并上传（与微信语音时长上限一致）。
//!
//! 浏览器媒体调用一律走 `components::voice::runtime::ClipRecorder`（`web_sys`
//! 音频 API 唯一落点）；本模块只做状态机与上传编排，可在 host 上编译/单测。

use dioxus::prelude::*;

use crate::api::finance::upload_attachment;
use crate::api::voice::ASR_CONTAINER_MIME;
use crate::components::voice::runtime::ClipRecorder;
use crate::hooks::use_attachments::PendingAttachment;
use crate::store::toast::ToastState;

/// 语音消息最长时长（毫秒）：与微信对齐 60 秒，到时自动停止并上传
pub const MAX_VOICE_RECORDING_MS: u64 = 60_000;
/// 语音消息最长时长（秒），界面展示与测试用
pub const MAX_VOICE_RECORDING_SECS: u32 = 60;
/// 录音计时刷新间隔（毫秒）：250ms 节流，界面按秒显示
const RECORDING_TICK_MS: u32 = 250;

/// 语音消息附件的文件名（固定 `.webm` 后缀；MIME 由上传 Blob 显式指定）
pub fn voice_message_file_name(now_ms: f64) -> String {
    format!("voice-{}.webm", now_ms.max(0.0) as u64)
}

/// 录音时长展示（`mm:ss`）
pub fn format_voice_duration(secs: u32) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// 上传录制好的音频字节，返回待发送附件（`voice=true`，进入语音消息特化路径）。
///
/// ⚠️ Blob 的 type 必须显式设 [`ASR_CONTAINER_MIME`]：后端按 `audio/*` 才归为
/// 音频附件（内联音频播放 / 描述转写 / 语音消息校验）；靠 `.webm` 后缀推断会得到
/// `video/webm`，被归成视频附件。
pub async fn upload_voice_bytes(
    bytes: Vec<u8>,
    file_name: String,
) -> Result<PendingAttachment, String> {
    if bytes.is_empty() {
        return Err("没有录到音频内容，请重试".to_string());
    }
    let parts = js_sys::Array::new();
    let uint8_array = js_sys::Uint8Array::new_with_length(bytes.len() as u32);
    uint8_array.copy_from(&bytes);
    parts.push(&uint8_array);
    let blob_bag = web_sys::BlobPropertyBag::new();
    blob_bag.set_type(ASR_CONTAINER_MIME);
    let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &blob_bag)
        .map_err(|_| "无法构造音频数据".to_string())?;

    let form = web_sys::FormData::new().map_err(|_| "无法初始化上传表单".to_string())?;
    let _ = form.append_with_str("purpose", "message");
    let _ = form.append_with_blob_and_filename("file", &blob, &file_name);

    let detail = upload_attachment(form)
        .await
        .map_err(|e| format!("上传语音消息失败: {}", e))?;
    Ok(PendingAttachment {
        id: detail.id,
        name: detail.original_name,
        voice: true,
    })
}

/// 语音消息录制状态 + 切换入口
#[derive(Clone, Copy)]
pub struct VoiceMessageComposer {
    /// 正在录音（再点一次按钮结束并上传；到 60 秒自动结束）
    pub recording: Signal<bool>,
    /// 正在申请麦克风并启动录制（按钮显示 Loading 并禁用）
    pub starting: Signal<bool>,
    /// 正在上传录好的音频（按钮显示 Loading 并禁用）
    pub uploading: Signal<bool>,
    /// 已录秒数（0..=60，供界面展示计时）
    pub elapsed_secs: Signal<u32>,
    /// 点击按钮：空闲 → 开始录音；录音中 → 停止并上传进待发送附件
    pub on_toggle: Callback<()>,
}

/// 初始化语音消息录制状态机（挂在输入区组件内）
///
/// `attachments_uploading` 是附件上传队列的全局上传态（`AttachmentComposer::uploading`）：
/// 普通附件还在上传时不允许开始录音，避免「文件后落进待发送列表 + 语音独占」竞态。
pub fn use_voice_message_composer(
    toast: ToastState,
    pending: Signal<Vec<PendingAttachment>>,
    attachments_uploading: Signal<bool>,
) -> VoiceMessageComposer {
    let mut recording = use_signal(|| false);
    let mut starting = use_signal(|| false);
    let mut uploading = use_signal(|| false);
    let elapsed_secs = use_signal(|| 0u32);
    // 录音代次：开始 / 停止各自增一次，计时任务凭它识别自己是否已被新录音取代
    let mut recording_gen = use_signal(|| 0u64);
    // 录音器句柄留在组件内：卸载时随 signal 一起 drop，ClipRecorder::drop 会停麦克风
    let mut active = use_signal(|| Option::<ClipRecorder>::None);

    // 停止并上传：再次点击按钮 / 60 秒到时自动触发共用。
    // `take()` 幂等，手动与自动同时触发的竞态下只有一方拿到 clip。
    let stop_and_upload = Callback::new(move |_| {
        let stopped = active.write().take();
        let Some(clip) = stopped else {
            recording.set(false);
            return;
        };
        recording.set(false);
        recording_gen += 1;
        uploading.set(true);
        let mut pending_list = pending;
        let mut uploading_done = uploading;
        let tx = toast;
        spawn(async move {
            match clip.stop_and_collect().await {
                Ok(bytes) => {
                    let file_name = voice_message_file_name(js_sys::Date::now());
                    match upload_voice_bytes(bytes, file_name).await {
                        Ok(att) => {
                            tracing::info!(
                                attachment_id = %att.id,
                                name = %att.name,
                                "语音消息已上传，进入待发送附件"
                            );
                            // 语音消息特化：待发送只保留这一个语音附件（与微信同口径）
                            let mut list = pending_list.write();
                            list.clear();
                            list.push(att);
                            drop(list);
                            tx.success("语音消息已加入待发送附件，点「发送」送出");
                        }
                        Err(msg) => tx.error(msg),
                    }
                }
                Err(e) => tx.error(format!("结束录音失败: {}", e)),
            }
            uploading_done.set(false);
        });
    });

    let on_toggle = Callback::new(move |_| {
        if uploading() || starting() {
            return;
        }
        if recording() {
            stop_and_upload.call(());
            return;
        }
        // 空闲 → 开始录音前置校验（语音消息只能有一个语音附件，且不与上传中的文件竞态）
        if attachments_uploading() {
            toast.warning("附件上传中，请等待完成后再录制语音");
            return;
        }
        if pending.peek().iter().any(|a| !a.voice) {
            toast.warning("语音消息只能单独发送，请先发送或移除现有附件");
            return;
        }
        starting.set(true);
        let mut active_slot = active;
        let mut recording_on = recording;
        let mut starting_done = starting;
        let mut elapsed_slot = elapsed_secs;
        let mut gen_slot = recording_gen;
        let stop_fn = stop_and_upload;
        let tx = toast;
        spawn(async move {
            match ClipRecorder::start().await {
                Ok(clip) => {
                    active_slot.set(Some(clip));
                    recording_on.set(true);
                    elapsed_slot.set(0);
                    gen_slot += 1;
                    let my_gen = *gen_slot.peek();
                    // 启动完成，按钮从 Loading 切到「录音中（可点停止）」
                    starting_done.set(false);
                    // 60 秒上限：同一任务内按 tick 刷新已录秒数，到达上限自动停止并上传
                    // （不嵌套 spawn：停止 / 卸载后循环自然退出）
                    let started_at = js_sys::Date::now();
                    loop {
                        gloo_timers::future::TimeoutFuture::new(RECORDING_TICK_MS).await;
                        if *gen_slot.peek() != my_gen || !recording_on() {
                            break;
                        }
                        let elapsed_ms = (js_sys::Date::now() - started_at).max(0.0);
                        let secs =
                            ((elapsed_ms / 1000.0).floor() as u32).min(MAX_VOICE_RECORDING_SECS);
                        if *elapsed_slot.peek() != secs {
                            elapsed_slot.set(secs);
                        }
                        if elapsed_ms >= MAX_VOICE_RECORDING_MS as f64 {
                            stop_fn.call(());
                            break;
                        }
                    }
                    return;
                }
                Err(e) => tx.error(format!(
                    "无法开始录音（请检查麦克风权限与浏览器支持）: {}",
                    e
                )),
            }
            starting_done.set(false);
        });
    });

    VoiceMessageComposer {
        recording,
        starting,
        uploading,
        elapsed_secs,
        on_toggle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_file_name_keeps_webm_suffix_and_audio_container() {
        assert_eq!(
            voice_message_file_name(1_700_000_000_123.0),
            "voice-1700000000123.webm"
        );
        assert_eq!(voice_message_file_name(-1.0), "voice-0.webm");
        // 关键契约：上传 MIME 必须显式 audio/*，不能走 `.webm` 后缀推断（那是 video/webm）
        assert!(common::mime::normalize(ASR_CONTAINER_MIME).starts_with("audio/"));
        assert_eq!(
            common::mime::infer_mime_type(&voice_message_file_name(1.0)),
            "video/webm",
            "后缀推断与显式 MIME 的差异正是必须显式设 Blob type 的原因"
        );
    }

    #[test]
    fn voice_duration_format_and_sixty_second_cap() {
        assert_eq!(MAX_VOICE_RECORDING_SECS, 60);
        assert_eq!(MAX_VOICE_RECORDING_MS, 60_000);
        assert_eq!(format_voice_duration(0), "00:00");
        assert_eq!(format_voice_duration(9), "00:09");
        assert_eq!(format_voice_duration(59), "00:59");
        assert_eq!(format_voice_duration(MAX_VOICE_RECORDING_SECS), "01:00");
    }
}
