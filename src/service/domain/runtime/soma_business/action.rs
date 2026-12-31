//! 有机体动作（会话产出的外部副作用）
//!
//! 动作由通路会话 `emit_action` 产出，中枢按注册顺序交给匹配的 [`Effector`] 落地；
//! 动作只描述「要对外发生什么」，怎么投递（消息路由 / 展示投影 / 渠道适配）属于
//! 效应器的业务实现。
//!
//! [`Effector`]: crate::service::domain::runtime::soma::Effector

use crate::models::cortex_types::TokenUsage;
use crate::models::events::ReflexOutputEvent;
use crate::models::message::Message;
use std::sync::Arc;

/// 有机体动作
#[derive(Debug, Clone)]
pub enum OrganismAction {
    /// 思考流式增量（实时展示扩展点，效应器可合并 / 节流）
    ThinkDelta {
        /// 助手正文增量
        content: String,
        /// 推理内容增量
        reasoning: String,
    },
    /// 一轮模型调用完成（轮次级投影：推理摘要 + 助手输出）
    ThinkRound {
        /// 本 Run 内 0 基轮次
        round: usize,
        /// 本轮推理内容（流式增量按序拼接）
        reasoning: String,
        /// 本轮助手输出（工具调用轮的助手说明或最终答复）
        content: String,
        /// 本轮实际下发的思考强度（0–100）；`None` = 未下发
        thinking_intensity: Option<u8>,
        /// 本轮工具调用数量（0 = 最终答复轮）
        tool_call_count: usize,
        /// 本轮模型 token 用量（投影 / 轨迹 / 运行态统计共用）
        usage: TokenUsage,
        /// 本轮模型调用耗时（毫秒）
        duration_ms: u64,
    },
    /// 反射通路输出事件（快通路帧 / 介入判定 / 丢弃留痕）
    ///
    /// 动作只表达「要对外发布一条反射输出」；发布到哪个 topic、怎么投影由
    /// [`ReflexOutputEffector`](super::ReflexOutputEffector) 决定。
    ReflexOutput {
        /// 反射输出事件（含 agent_id 与最小载荷，不复制整帧原始 body）
        event: ReflexOutputEvent,
    },
    /// 语音 turn 提交：一次发言 = 一条消息（user 全文 + assistant）
    ///
    /// 语音通话的提交点：**不走 `Reply`** —— `Reply` 经 `RuntimeReplySender` 落一条
    /// Pending 消息并再触发消费，而语音通话的消息「只有记录、没有待办」：两条都
    /// 直接 `Processed` 落库（不经 Pending 队列、不做 recovery 重投）。
    VoiceTurn {
        /// 通话锚（= 通话任务 ID）
        voice_id: String,
        /// 本 turn 的段序号（提交时最后一条 Utterance 的 seq）
        seq: u64,
        /// 本次发言的全文（turn 内各段拼接）
        transcript: String,
        /// 大脑最终答复正文
        reply: String,
        /// 本轮工具产出的附件 / 产物（final 正文漏写引用时查漏补缺）
        produced: Vec<crate::models::produced_resource::ProducedResource>,
    },
    /// 语音思考流结束（收尾边界：不带任何正文载荷）
    ///
    /// 语音 turn 的正文唯一来源是 [`OrganismAction::ThinkDelta`]（口器官逐句切句、
    /// 逐句送 TTS）。本动作只回答「这条思考流到此为止」：口器官收到后把**无句末标点
    /// 的尾句**冲出来送 TTS（`SentenceCutter::flush`）。
    ///
    /// 为什么不复用 `ThinkRound` / `VoiceTurn`：中枢的动作派发是「按注册顺序匹配到
    /// 第一个 supports 的效应器」（`soma/system.rs::enqueue_action`）——`ThinkRound`
    /// 归 `ThinkOutputEffector`（AOP 投影）、`VoiceTurn` 归 `VoiceTurnEffector`（提交点），
    /// 口器官抢走它们会让投影 / 提交断掉。本动作是只在语音 Run 末一条发的独立边界。
    VoiceSpeechEnd {
        /// 通话锚
        voice_id: String,
    },
    /// 最终答复：回答触发本轮思考的这条消息
    ///
    /// 携带触发消息本体，由效应器按业务规则决定投递对象（对等回复 / 用户回复 /
    /// 哨兵放弃等），会话不承担消息路由策略。
    Reply {
        /// 触发本轮思考的消息（答复对象与线程上下文）
        to: Arc<Message>,
        /// 最终答复正文
        content: String,
        /// 本轮工具产出的附件 / 产物（final 正文漏写引用时据此查漏补缺）
        ///
        /// 由会话跨轮累积（每次 `OrganismSignal::ToolResult.produced` 累加）；
        /// 效应器在哨兵判定**之后**、落库**之前**把未引用的补到正文末尾。
        produced: Vec<crate::models::produced_resource::ProducedResource>,
    },
}

/// 轨迹写穿用序列化（与旧 `think_trace` 轮次明细字段同口径）
impl serde::Serialize for OrganismAction {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = match self {
            Self::ThinkDelta { content, reasoning } => serde_json::json!({
                "type": "think_delta",
                "content": content,
                "reasoning": reasoning,
            }),
            Self::ThinkRound {
                round,
                reasoning,
                content,
                thinking_intensity,
                tool_call_count,
                usage,
                duration_ms,
            } => serde_json::json!({
                "type": "think_round",
                "round": round,
                "reasoning": reasoning,
                "content": content,
                "thinking_intensity": thinking_intensity,
                "tool_call_count": tool_call_count,
                "usage": serde_json::to_value(usage).unwrap_or(serde_json::Value::Null),
                "duration_ms": duration_ms,
            }),
            Self::ReflexOutput { event } => serde_json::json!({
                "type": "reflex_output",
                "agent_id": event.agent_id,
                "output_kind": event.output_kind,
                "action_key": event.action_key,
                "route": event.payload.get("route"),
                "frame_kind": event.payload.get("frame_kind"),
                "trace_run_id": event.payload.get("trace_run_id"),
                "trace_round": event.payload.get("trace_round"),
                "load_state": event.payload.get("load_state"),
            }),
            Self::Reply { to, content, .. } => serde_json::json!({
                "type": "reply",
                "message_id": to.po.id,
                "content": content,
            }),
            Self::VoiceTurn {
                voice_id,
                seq,
                transcript,
                reply,
                ..
            } => serde_json::json!({
                "type": "voice_turn",
                "voice_id": voice_id,
                "seq": seq,
                "transcript_chars": transcript.chars().count(),
                "reply_chars": reply.chars().count(),
            }),
            Self::VoiceSpeechEnd { voice_id } => serde_json::json!({
                "type": "voice_speech_end",
                "voice_id": voice_id,
            }),
        };
        value.serialize(serializer)
    }
}
