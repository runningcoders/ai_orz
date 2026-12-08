//! 反射通道的入站刺激：刻意不走 `messages` 表，也不要求自然语言。
//!
//! `SensorSignal` 是**开放结构**（source/kind 都是字符串，payload 是 JSON）：
//! 屏幕帧、键鼠事件、外部设备、手工注入都共用一种形状，协议语义留给下层规则集/IDL，
//! pkg 层不替业务枚举「什么叫一次按键」。

use common::constants::utils::current_timestamp_ms;
use serde::{Deserialize, Serialize};

use crate::models::cortex_types::ImagePart;

/// 单通道缓冲上限：有界缓冲，避免快通道入站无限积压拖爆内存。
pub const DEFAULT_SIGNAL_CAPACITY: usize = 256;

/// 单帧最多注入的图片数（与正常唤醒共用 `common::mime` 的同一事实源）。
pub const MAX_IMAGES_PER_SIGNAL: usize = common::mime::MAX_VISION_IMAGES;

/// 一次原始刺激（非 message 输入）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorSignal {
    /// 来源标识：`screen` / `keyboard` / `manual` / 业务自定义
    pub source: String,
    /// 刺激类型：开放字符串，由规则集事实键或 IDL 约定解释
    pub kind: String,
    /// 原始载荷（框架不解释）
    pub payload: serde_json::Value,
    /// 到达时间（毫秒，进程统一时钟）
    pub at_ms: i64,
}

impl SensorSignal {
    pub fn new(
        source: impl Into<String>,
        kind: impl Into<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            source: source.into(),
            kind: kind.into(),
            payload,
            at_ms: current_timestamp_ms(),
        }
    }

    /// 从开放 payload 中提取图像 part（小脑 / 大脑共用的唯一入口）。
    ///
    /// 约定：支持 OpenAI vision 的 `data:<mime>;base64,` 字符串、`image_url` 对象、
    /// `{mime_type/data_base64}` 形态；裸 base64 仅在键名像图像（image/screenshot/
    /// frame/png/jpg…）时才认，避免把普通长文本误判成图片。去重、限量、限大小，
    /// 非法/过大直接跳过——快通道不因一张脏图失败。
    pub fn images(&self) -> Vec<ImagePart> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        collect_images(&self.payload, None, &mut out, &mut seen);
        out.truncate(MAX_IMAGES_PER_SIGNAL);
        out
    }
}

fn collect_images(
    value: &serde_json::Value,
    key_hint: Option<&str>,
    out: &mut Vec<ImagePart>,
    seen: &mut std::collections::HashSet<String>,
) {
    use serde_json::Value;
    if out.len() >= MAX_IMAGES_PER_SIGNAL {
        return;
    }
    match value {
        Value::String(text) => {
            if let Some(part) = image_from_string(text, key_hint) {
                push_image(part, out, seen);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_images(item, key_hint, out, seen);
                if out.len() >= MAX_IMAGES_PER_SIGNAL {
                    return;
                }
            }
        }
        Value::Object(map) => {
            // 标准 ImagePart 形态：{mime_type, data_base64}
            let mime = map
                .get("mime_type")
                .or_else(|| map.get("mime"))
                .and_then(Value::as_str);
            let data = map
                .get("data_base64")
                .or_else(|| map.get("base64"))
                .and_then(Value::as_str);
            if let (Some(mime), Some(data)) = (mime, data)
                && let Some(part) = image_from_parts(mime, data)
            {
                push_image(part, out, seen);
                return;
            }
            for (key, child) in map {
                let hint = key_hint.unwrap_or(key);
                collect_images(child, Some(hint), out, seen);
                if out.len() >= MAX_IMAGES_PER_SIGNAL {
                    return;
                }
            }
        }
        _ => {}
    }
}

fn image_from_string(text: &str, key_hint: Option<&str>) -> Option<ImagePart> {
    // data URL：无论键名都能确定是图片。
    if let Some(rest) = text.strip_prefix("data:") {
        let (mime, data) = rest.split_once(";base64,")?;
        return image_from_parts(mime, data);
    }
    // 裸 base64：只在图像语义的键下认。
    let hint = key_hint?.to_ascii_lowercase();
    let image_key = [
        "image",
        "screenshot",
        "screen",
        "frame",
        "png",
        "jpg",
        "jpeg",
        "webp",
    ]
    .iter()
    .any(|key| hint.contains(key));
    if image_key && looks_like_base64(text) {
        let mime = if hint.contains("jpg") || hint.contains("jpeg") {
            "image/jpeg"
        } else if hint.contains("webp") {
            "image/webp"
        } else {
            "image/png"
        };
        return image_from_parts(mime, text);
    }
    None
}

fn image_from_parts(mime: &str, data: &str) -> Option<ImagePart> {
    // 白名单 / 归一 / 大小上限统一来自 `common::mime`，与正常唤醒同一事实源。
    let mime_type = common::mime::vision_image_mime(mime)?;
    let data = data.trim();
    if data.is_empty()
        || data.len() > common::mime::MAX_VISION_IMAGE_BASE64_LEN
        || !looks_like_base64(data)
    {
        return None;
    }
    Some(ImagePart {
        mime_type: mime_type.to_string(),
        data_base64: data.to_string(),
    })
}

fn push_image(
    part: ImagePart,
    out: &mut Vec<ImagePart>,
    seen: &mut std::collections::HashSet<String>,
) {
    if out.len() >= MAX_IMAGES_PER_SIGNAL || !seen.insert(part.data_base64.clone()) {
        return;
    }
    out.push(part);
}

/// 长且只含 base64 字符 = 二进制载荷，不当作模型可读 JSON 文本。
pub(crate) fn looks_like_base64(text: &str) -> bool {
    text.len() > 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// 拼成 OpenAI vision 标准 data URL。
pub(crate) fn data_url(image: &ImagePart) -> String {
    format!("data:{};base64,{}", image.mime_type, image.data_base64)
}

/// 文本化判定载荷：图像 / 二进制不塞进文本上下文。
///
/// 图片已经作为视觉 part 注入模型；文本通道只留占位符，避免 base64 吃光 token。
/// 关键帧、trace、内部消息正文共用这一处口径。
pub(crate) fn sanitized_payload_text(payload: &serde_json::Value) -> String {
    serde_json::to_string(&redact_binary(payload)).unwrap_or_default()
}

/// 递归替换二进制载荷：data URL 与长 base64 字符串换成占位符。
pub(crate) fn redact_binary(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(text) if text.starts_with("data:image/") || looks_like_base64(text) => {
            Value::String("[二进制图像已省略：已作为视觉输入注入]".to_string())
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_binary).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), redact_binary(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// 有界刺激队列：满时**丢最旧**。
///
/// 快通道积压几乎只发生在小脑阻塞期间。此时「保新」比「全保」更重要——动作是
/// 基于当前画面发的，拿着几百帧前的局势做判断比丢帧更糟；而且旧帧即使留下，
/// 依赖它的后续帧也早已过期。`closed` 只用于让生产方知道会话已停。
#[derive(Debug)]
pub(crate) struct SignalQueue {
    slots: std::sync::Mutex<std::collections::VecDeque<SensorSignal>>,
    capacity: usize,
    closed: std::sync::atomic::AtomicBool,
}

impl SignalQueue {
    fn new(capacity: usize) -> Self {
        Self {
            slots: std::sync::Mutex::new(std::collections::VecDeque::new()),
            capacity: capacity.max(1),
            closed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 入队；满了丢最旧。返回本帧是否发生了丢弃（供诊断）。
    fn push(&self, signal: SensorSignal) -> bool {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let mut dropped = false;
        while slots.len() >= self.capacity {
            slots.pop_front();
            dropped = true;
        }
        slots.push_back(signal);
        dropped
    }

    /// 取走当前已到帧（时间正序），最多 `max` 条。
    ///
    /// 上限只为防极端积压让单轮跑太久；正常积压量级（几十帧）远低于它。
    pub(crate) fn drain(&self, max: usize) -> Vec<SensorSignal> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let take = slots.len().min(max);
        slots.drain(..take).collect()
    }

    fn close(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// 会话持有者分给生产者的发送端（可克隆，跨 task 传递）
#[derive(Debug, Clone)]
pub struct ReflexSignalSender(std::sync::Arc<SignalQueue>);

impl ReflexSignalSender {
    /// 投递；会话已停止时返回 `false`。队列满不失败——自己丢最旧。
    pub async fn publish(&self, signal: SensorSignal) -> bool {
        self.try_publish(signal)
    }

    /// 非阻塞投递；语义与 [`Self::publish`] 相同（队列从不阻塞生产者）。
    pub fn try_publish(&self, signal: SensorSignal) -> bool {
        if self.0.is_closed() {
            return false;
        }
        self.0.push(signal);
        true
    }
}

/// 有界通道：session 持有接收端，调用方持有若干 sender
#[derive(Debug)]
pub(crate) struct ReflexSignalChannel {
    queue: std::sync::Arc<SignalQueue>,
    taken: bool,
}

impl ReflexSignalChannel {
    pub(crate) fn new() -> Self {
        Self {
            queue: std::sync::Arc::new(SignalQueue::new(DEFAULT_SIGNAL_CAPACITY)),
            taken: false,
        }
    }

    pub(crate) fn sender(&self) -> ReflexSignalSender {
        ReflexSignalSender(std::sync::Arc::clone(&self.queue))
    }

    /// 把接收端交给 tick 循环；重复取返回 `None`（一个会话只有一个循环）。
    pub(crate) fn take(&mut self) -> Option<std::sync::Arc<SignalQueue>> {
        if self.taken {
            return None;
        }
        self.taken = true;
        Some(std::sync::Arc::clone(&self.queue))
    }

    pub(crate) fn is_taken(&self) -> bool {
        self.taken
    }

    /// 会话停止后不再接收：生产者拿到的 `publish` 会返回 `false`。
    pub(crate) fn close(&self) {
        self.queue.close();
    }
}

#[cfg(test)]
#[path = "signal_tests.rs"]
mod tests;
