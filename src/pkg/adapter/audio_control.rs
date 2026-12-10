//! 语音**入站**控制帧编解码（唯一翻译点：**纯函数，零 IO**）
//!
//! # 与 `adapter/audio.rs` 的分工
//!
//! ```text
//! adapter/audio.rs         出站 codec：文本 → TTS 报文、ASR 报文 → 转写（纯函数）
//! adapter/audio_control.rs 入站 codec：前端控制帧 JSON → AudioControlFrame（纯函数）
//! ```
//!
//! 两者都是**入口协议形态**（红线 1「ASR/TTS 只落 adapter 入口层」的同一条边界），
//! 所以放在同一层同一目录；控制帧不是「刺激」，因此**不落 `pkg/reflex/`**——那里
//! 是「刺激 → 分流 → 决策」的通道，而 barge_in 是一个**已经判完的指令**
//! （VAD 在浏览器侧已经判定了「用户在说话」），不需要再被谁判一次。
//!
//! # 为什么变体全空（W8 ① 的结构性保证）
//!
//! [`AudioControlFrame`] 的三个变体**没有任何字段**。音频字节要进这个类型，
//! 就必须先加字段——而加字段这件事本身是显式的、可评审的。
//! 「有字段但约定不用」与「根本没有字段」不是同一强度的约束，本模块选后者：
//! 字节在**类型定义层**就无从出现，而不是靠调用侧自律。
//!
//! # 未知 kind 必须报错
//!
//! 不认识的 `kind` 一律 `Err`，**不做静默降级**（不落到「当 VadStart 处理」一类的
//! 兜底）：控制帧是**控制面**，猜错一个 kind 的后果是「该打断的没打断」或
//! 「不该打断的被打断」，两者都比一次显式报错严重。

use common::error::{Error, ErrorCode, ErrorField, Result};
use serde_json::Value;

// ==================== 错误构造（本模块唯一构造点） ====================
//
// 与 `adapter/audio.rs` 同因：`err!` 的 inline `field: {..}` 分支展开为
// `field.into()`，而 `ErrorField` 未实现 `From<serde_json::Value>`，编译不过。
// 统一走 helper 让 `kind` 判别字段只有一条写入路径（测试靠 `field.kind` 区分形态）。

/// 构造带 `kind` 判别字段的错误
fn kind_error(kind: &str, code: ErrorCode, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert("kind".to_string(), Value::String(kind.to_string()));
    Error::new(code, message).with_field(field)
}

/// 控制帧 `kind` 字段：用户打断（VAD 判定「用户在说话」后前端立即上报）
pub const CONTROL_KIND_BARGE_IN: &str = "barge_in";
/// 控制帧 `kind` 字段：语音起点（VAD 判定开口）
pub const CONTROL_KIND_VAD_START: &str = "vad_start";
/// 控制帧 `kind` 字段：语音终点（VAD 判定停顿）
pub const CONTROL_KIND_VAD_END: &str = "vad_end";

/// 语音**入站**控制帧（三个变体全空：只有判别位，**无任何字段**）
///
/// | 变体 | 语义 | 消费侧动作 |
/// |---|---|---|
/// | [`BargeIn`](Self::BargeIn) | 用户在机器说话期间开口 | abort 在飞的 TTS 合成 |
/// | [`VadStart`](Self::VadStart) | 检测到语音起点 | 计数 / 留痕 |
/// | [`VadEnd`](Self::VadEnd) | 检测到语音终点 | 计数 / 留痕 |
///
/// 三者都**不载正文**（正文走 messages 表，见 `stream.rs` 模块文档），
/// 也都**不载音频字节**（ASR 上行音频走 `AudioGateway::transcribe` 的入参）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioControlFrame {
    /// 打断：用户在机器说话期间开口
    BargeIn,
    /// VAD 语音起点
    VadStart,
    /// VAD 语音终点
    VadEnd,
}

impl AudioControlFrame {
    /// 线缆上的 `kind` 取值（与 [`decode_control_frame`] 的接受集**同源**）
    pub fn kind(&self) -> &'static str {
        match self {
            Self::BargeIn => CONTROL_KIND_BARGE_IN,
            Self::VadStart => CONTROL_KIND_VAD_START,
            Self::VadEnd => CONTROL_KIND_VAD_END,
        }
    }

    /// 该帧是否需要**立即**执行取消（只有 barge_in 需要）
    ///
    /// 抽成方法而不是在各处 `match`：消费侧、「是否需要取消」的判定与未来新增
    /// 帧类型时必须同时被回答，散落写会漏掉一处（新增变体时 match 会被编译器强制
    /// 补齐，而 `if frame == BargeIn` 不会）。
    pub fn requires_cancel(&self) -> bool {
        match self {
            Self::BargeIn => true,
            Self::VadStart | Self::VadEnd => false,
        }
    }
}

/// 控制帧**唯一**允许出现的字段名
///
/// 与 [`AudioControlFrame::kind`] 的取值集合同源：允许字段集只有这一个元素，
/// 多一个键就整帧拒绝（见 [`decode_control_frame`] 第 3 步）。
const CONTROL_FIELD_KIND: &str = "kind";

/// 解码一条入站控制帧（纯函数，无 IO、无 async）
///
/// 接受形态（唯一一种，不宽松）：
/// ```json
/// { "kind": "barge_in" | "vad_start" | "vad_end" }
/// ```
///
/// 逐分支显式回答（**无 `_ =>` 兜底**）：
/// 1. 顶层不是 JSON object → `Err(kind=malformed_control_frame)`
/// 2. 缺 `kind` 键 / `kind` 非字符串 → `Err(kind=malformed_control_frame)`
/// 3. **出现 `kind` 之外的任何键** → `Err(kind=unexpected_control_frame_field)`，
///    `field.name` 带第一个被拒的键名
/// 4. `kind` 字符串不在三个已知值内 → `Err(kind=unknown_control_frame)`，`field.received` 带原文
/// 5. 命中 → `Ok(frame)`
///
/// 顺序说明：先答「你有没有说清」（2 缺 kind），再答「你多塞了什么」（3 未知字段），
/// 最后答「你说了我不认识的话」（4 未知值）——三件事的处置方向不同，不能合并成
/// 一类错误，否则联调时无法判断该改前端还是改后端。
///
/// # 为什么第 3 步要「拒」而不是「忽略」（W8 从类型层漏到线协议层的唯一口子）
///
/// 三个变体全空，所以在**类型层**没有任何位置能放字节——但线缆上仍可以多塞一个键：
///
/// ```json
/// { "kind": "barge_in", "data_base64": "SUQz..." }
/// ```
///
/// 若解码「忽略未知键」，这条报文会被当成合法的 `BargeIn` 接受，字节在报文里
/// 完整流过一遍而没有任何一处拒绝它。**类型层的 0 字段只约束解出来的值，不约束
/// 进来的报文**。所以这里把键集合收紧成严格等于 `{kind}`：让「往控制帧里塞东西」
/// 在**校验期**失败，而不是悄悄流过。
///
/// 等价于 serde 的 `deny_unknown_fields`，但本模块的解码是手工 `Value` 分支
/// （没有 derive 的 struct 可以挂那个属性），故以显式键集校验实现同一语义，
/// 并且更严一档：连「kind 之外的任意键」都拒，不依赖字段类型推导。
pub fn decode_control_frame(value: &Value) -> Result<AudioControlFrame> {
    let Some(object) = value.as_object() else {
        return Err(kind_error(
            "malformed_control_frame",
            ErrorCode::InvalidRequest,
            "语音控制帧必须是 JSON 对象".to_string(),
        ));
    };
    // 第 2 步：缺 kind / kind 非字符串
    let Some(kind_value) = object.get(CONTROL_FIELD_KIND) else {
        return Err(kind_error(
            "malformed_control_frame",
            ErrorCode::InvalidRequest,
            "语音控制帧缺少 kind 字段".to_string(),
        ));
    };
    let Some(kind) = kind_value.as_str() else {
        return Err(kind_error(
            "malformed_control_frame",
            ErrorCode::InvalidRequest,
            "语音控制帧的 kind 必须是字符串".to_string(),
        ));
    };
    // 第 3 步：键集合必须严格等于 {kind}
    if let Some(unexpected) = object.keys().find(|key| key.as_str() != CONTROL_FIELD_KIND) {
        let mut error = kind_error(
            "unexpected_control_frame_field",
            ErrorCode::InvalidRequest,
            format!("语音控制帧不允许携带 kind 之外的字段：{unexpected}"),
        );
        if let Some(field) = error.field.as_mut() {
            field.insert("name".to_string(), Value::String(unexpected.clone()));
        }
        return Err(error);
    }
    // 第 4 步：kind 取值必须在已知集合内
    match kind {
        CONTROL_KIND_BARGE_IN => Ok(AudioControlFrame::BargeIn),
        CONTROL_KIND_VAD_START => Ok(AudioControlFrame::VadStart),
        CONTROL_KIND_VAD_END => Ok(AudioControlFrame::VadEnd),
        other => {
            let mut error = kind_error(
                "unknown_control_frame",
                ErrorCode::InvalidRequest,
                format!("未知的语音控制帧 kind：{other}"),
            );
            if let Some(field) = error.field.as_mut() {
                field.insert("received".to_string(), Value::String(other.to_string()));
            }
            Err(error)
        }
    }
}

/// 控制帧入站入口：JSON 字节 → 帧
///
/// 这只是把「字节 → JSON → 帧」两步串起来，仍属纯函数（零 IO）。
/// 拆成独立函数是为了让**入口层**（未来接 HTTP / WS 时）只需一次调用，
/// 且让「非 UTF-8 / 非 JSON」这两类脏输入有唯一的报错形态。
pub fn decode_control_frame_bytes(bytes: &[u8]) -> Result<AudioControlFrame> {
    let text = std::str::from_utf8(bytes).map_err(|e| {
        kind_error(
            "malformed_control_frame",
            ErrorCode::InvalidRequest,
            format!("语音控制帧不是合法 UTF-8：{e}"),
        )
    })?;
    let value: Value = serde_json::from_str(text).map_err(|e| {
        kind_error(
            "malformed_control_frame",
            ErrorCode::InvalidRequest,
            format!("语音控制帧不是合法 JSON：{e}"),
        )
    })?;
    decode_control_frame(&value)
}
