//! Agent 摘要展示分组（头像信息气泡 / 聊天侧栏 Agent Tab 共用）
//!
//! 抽取动机：这两处的「身份行 + 状态徽章行」此前逐字重复，只靠注释约定「同源」，
//! 任一侧改样式就会静默漂移。收成一份实现后，展示口径只有一处。
//!
//! 用普通函数而非 `#[component]`：Dioxus 的 Props derive 要求字段实现 `PartialEq`，
//! 而 common 的 `GetAgentResponse` 未实现（不为展示层需要污染共享数据契约）。

use common::api::GetAgentResponse;
use dioxus::prelude::*;
use dioxus_router::Link;

use crate::utils::{
    agent_lifecycle_badge, agent_lifecycle_text, agent_runtime_badge, agent_runtime_text,
    avatar_initials, tag_chip,
};

/// Agent 身份行：头像 + 名称 + 类型。
///
/// `avatar_ring` 由调用方决定（一般传 `avatar_status_ring(agent.status)`，传空串则不叠环）。
/// ⚠️ 同一个展示单元内若已有 [`agent_badge_row`] 的生命周期徽章，
/// 头像环就是同一状态说第二遍（ui_design_system §4.4 状态语义唯一）→ 传空串。
pub fn agent_identity_row(agent: &GetAgentResponse, avatar_ring: &str) -> Element {
    rsx! {
        div { class: "flex items-center gap-2",
            div { class: "w-10 h-10 rounded-full bg-secondary text-secondary-content flex items-center justify-center font-bold {avatar_ring}",
                "{avatar_initials(&agent.name)}"
            }
            div { class: "flex-1 min-w-0",
                div { class: "font-semibold truncate", "{agent.name}" }
                div { class: "text-xs text-base-content/60", "类型：{agent.kind}" }
            }
        }
    }
}

/// Agent 状态与角色徽章行：生命周期徽章 + 运行时徽章 + 角色属性标签。
///
/// 三者配色/形状均走 `utils/status.rs` 单一事实源（状态走 `hud-badge` 语义色，
/// 属性走 `orz-tag` 中性 pill），禁止在此散写 DaisyUI 原始徽章类。
pub fn agent_badge_row(agent: &GetAgentResponse) -> Element {
    rsx! {
        div { class: "flex flex-wrap gap-1",
            span { class: "{agent_lifecycle_badge(agent.status)}",
                "{agent_lifecycle_text(agent.status)}"
            }
            span { class: "{agent_runtime_badge(agent.runtime_state)}",
                "{agent_runtime_text(agent.runtime_state)}"
            }
            for role in agent.roles.iter() {
                span { key: "{role}", class: "{tag_chip()}", "{role}" }
            }
        }
    }
}

/// 身份行右上角的管理入口：在详情页打开。
///
/// 这是「查看完整档案」而不是快捷交互，故与下方 [`agent_quick_actions`] 分开摆放。
/// 图标 + 原生 `title` hover，不占卡片纵向空间。
pub fn agent_detail_link(agent_id: &str) -> Element {
    let aid = agent_id.to_string();
    rsx! {
        Link {
            class: "btn hud-btn btn-ghost btn-xs btn-circle flex-none",
            title: "在详情页打开",
            to: crate::pages::Route::HrAgentDetail { id: aid },
            svg {
                width: 15, height: 15, view_box: "0 0 24 24",
                fill: "none", stroke: "currentColor", stroke_width: 1.9,
                path { d: "M14 4h6v6M20 4l-9 9M18 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4" }
            }
        }
    }
}

/// 签名下方的横向快捷功能组，对齐飞书个人名片：
/// 头像 → 姓名 → 个性签名 → **消息 / 通话 / 专注 图标组** → 个人信息字段。
///
/// 每个入口是「上图标 + 下文字」的方块卡片（飞书同款组合），不是裸图标圆钮。
///
/// 三个入口**不是同一场景的三种皮肤**，而是三种主体归属（2026-12-12 AMan 拍板）：
///
/// | 入口 | 前缀 | 主体 | 一拍由谁发 |
/// |---|---|---|---|
/// | 消息 | `agent:` | 我们的对话 | 你按发送，异步可久想 |
/// | 通话 | `call:` | 我们的对话 | 你说完一句，秒级互相响应 |
/// | 专注 | `reflex:` | **它自己**（内部 tick） | 它自己，几十毫秒 |
///
/// ⚠️ `reflex:` 前缀**不改名**：它是数据契约的一部分（`should_normalize_reflex_url`
/// 一类逻辑依赖它），只是界面文案改叫「专注」。曾经把「专注」绑到「在 AgentDetail
/// 视图里」这个视图位置上，是这个词被用得太广泛的根源——场景由入口定，不由视图定。
///
/// 后续再加视频等入口，照本函数同结构加 `Link` 即可，简介卡与信息页上部同时生效。
pub fn agent_quick_actions(agent_id: &str) -> Element {
    let aid = agent_id.to_string();
    rsx! {
        div { class: "flex items-center gap-2",
            // 消息入口：异步对话（你按发送，对方可以久想）。视图复用 AgentDetail，
            // 但场景是 Message —— 语音条不在这个入口出现（本期不开放）。
            Link {
                class: "btn hud-btn btn-ghost btn-sm flex-col h-14 w-16 gap-0.5",
                title: "进入消息（异步对话）",
                to: crate::pages::Route::Workspace {
                    view: Some(format!("agent:{aid}")),
                },
                // 图标与文案同为「消息」语义（对话气泡），不再用聚焦框图标
                svg {
                    width: 18, height: 18, view_box: "0 0 24 24",
                    fill: "none", stroke: "currentColor", stroke_width: 1.9,
                    path { d: "M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" }
                }
                span { class: "text-[11px] leading-none", "消息" }
            }
            // 专注入口：它自己在跑（内部 tick，几十毫秒一拍），语音只是纯输入手段。
            // 前缀仍是 `reflex:`（数据契约不变），进入时由 Workspace 确保状态位为 reflex，
            // 运行时信息 / 消息 / 事件中心全部复用该视图。
            Link {
                class: "btn hud-btn btn-ghost btn-sm flex-col h-14 w-16 gap-0.5",
                title: "进入专注模式（它自己在跑）",
                to: crate::pages::Route::Workspace {
                    view: Some(format!("reflex:{aid}")),
                },
                svg {
                    width: 18, height: 18, view_box: "0 0 24 24",
                    fill: "none", stroke: "currentColor", stroke_width: 1.9,
                    path { d: "M13 2L3 14h7l-1 8 10-12h-7l1-8z" }
                }
                span { class: "text-[11px] leading-none", "专注" }
            }
            // 通话入口：语音既是通道也是场景本身（要能插嘴）。前缀 `call:` 与
            // `reflex:` / `agent:` 三者互不相同 —— 场景靠前缀区分，不靠视图变体。
            // 图标用电话（听筒），与「消息」的对话气泡、「专注」的闪电互不混淆。
            Link {
                class: "btn hud-btn btn-ghost btn-sm flex-col h-14 w-16 gap-0.5",
                title: "进入通话（秒级互答）",
                to: crate::pages::Route::Workspace {
                    view: Some(format!("call:{aid}")),
                },
                svg {
                    width: 18, height: 18, view_box: "0 0 24 24",
                    fill: "none", stroke: "currentColor", stroke_width: 1.9,
                    path { d: "M22 16.92v3a2 2 0 0 1-2.18 2 19.79 19.79 0 0 1-8.63-3.07 19.5 19.5 0 0 1-6-6A19.79 19.79 0 0 1 2.12 4.18 2 2 0 0 1 4.11 2h3a2 2 0 0 1 2 1.72c.13.96.36 1.9.7 2.81a2 2 0 0 1-.45 2.11L8.09 9.91a16 16 0 0 0 6 6l1.27-1.27a2 2 0 0 1 2.11-.45c.91.34 1.85.57 2.81.7A2 2 0 0 1 22 16.92z" }
                }
                span { class: "text-[11px] leading-none", "通话" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// 两组入口分离：右上角详情圆钮 / 签名下方横向快捷组；均为图标 + hover 文案。
    #[test]
    fn agent_actions_are_icon_only_and_layered() {
        let src = include_str!("agent_summary.rs");
        let detail = src
            .find("pub fn agent_detail_link")
            .expect("agent_detail_link must exist");
        let quick = src
            .find("pub fn agent_quick_actions")
            .expect("agent_quick_actions must exist");
        let detail_body = &src[detail..quick];
        let quick_body = &src[quick..src.find("#[cfg(test)]").unwrap_or(src.len())];

        assert!(
            detail_body.contains("btn-circle"),
            "详情页入口必须是右上角圆钮"
        );
        assert!(detail_body.contains("title: \"在详情页打开\""));
        assert!(
            !detail_body.contains("进入专注模式"),
            "专注模式不属于右上角管理入口"
        );
        assert!(
            quick_body.contains("flex items-center gap-2"),
            "快捷组必须横向排列"
        );
        assert!(
            quick_body.contains("flex-col h-14 w-16"),
            "每个快捷入口必须是上图标下文字的方块卡片"
        );
        // F1-1：三个入口文案各自独立（消息 / 通话 / 专注），不再有「反射」这个词
        assert!(quick_body.contains("\"消息\""), "消息入口文案应为「消息」");
        assert!(quick_body.contains("\"通话\""), "通话入口文案应为「通话」");
        assert!(quick_body.contains("\"专注\""), "专注入口文案应为「专注」");
        assert!(
            !quick_body.contains("\"反射\""),
            "界面文案不再叫「反射」——那是运行模式名，不是入口场景名"
        );

        // F1-1：三个 `to` 前缀互不相同（场景靠前缀区分，不靠视图变体）
        for (prefix, why) in [
            ("agent:{aid}", "消息入口必须跳 agent:<id>"),
            (
                "reflex:{aid}",
                "专注入口必须跳 reflex:<id>（前缀是数据契约，不改名）",
            ),
            ("call:{aid}", "通话入口必须跳 call:<id>"),
        ] {
            assert!(quick_body.contains(prefix), "{why}");
        }

        // F1-1：两处 title 改到新口径（旧「进入专注模式（消息）」「进入反射模式（专注）」作废）
        assert!(
            quick_body.contains("title: \"进入消息（异步对话）\""),
            "消息入口 title 应写明「异步对话」这一主体归属"
        );
        assert!(
            quick_body.contains("title: \"进入专注模式（它自己在跑）\""),
            "专注入口 title 应写明「它自己在跑」，而不是「反射」"
        );
        assert!(
            quick_body.contains("title: \"进入通话（秒级互答）\""),
            "通话入口 title 应写明「秒级互答」"
        );

        // 三个图标语义互不混淆：气泡 / 闪电 / 听筒
        assert!(
            quick_body.contains("M21 15a2 2 0 0 1-2 2H7l-4 4V5"),
            "消息入口图标须为对话气泡语义"
        );
        assert!(
            quick_body.contains("M13 2L3 14h7l-1 8 10-12h-7l1-8z"),
            "专注入口图标须为闪电语义"
        );
        assert!(
            quick_body.contains("M22 16.92v3a2 2 0 0 1-2.18 2"),
            "通话入口图标须为电话听筒语义"
        );
        assert!(
            !quick_body.contains("M8 3H5a2 2 0 0 0-2 2v3"),
            "快捷入口不得再用聚焦框图标"
        );
        for label in ["进入消息", "进入专注模式", "进入通话", "在详情页打开"] {
            assert!(
                !src.contains(&format!("\"{label} →\"")),
                "{label} 不允许出现冗长按钮文案"
            );
        }
    }
}
