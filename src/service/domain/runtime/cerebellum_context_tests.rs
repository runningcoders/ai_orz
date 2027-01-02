//! 单元测试（拆分自 cerebellum_context.rs）
//! 用 #[path] 挂载保住模块层级，use super::* 仍可见父模块私有项。
//!
//! 只覆盖存活面：`ContextBundle` 装配/渲染、占比换算与容量取值。
//! 小脑思考强度专用装配（`render_within*` / `node_message_facts` / `render_for` 等）
//! 已随图引擎下线移除，对应用例亦已删除。

use super::*;
use crate::pkg::tokens::estimate_tokens;

/// 原三键信息搬进正文后必须逐字还在（形态变更最容易的失血点）
#[test]
fn render_keeps_identity_values_verbatim() {
    let bundle = ContextBundle::new().with_identity("agent-7f3a", "技术负责人");
    let rendered = bundle.render();
    assert!(
        rendered.contains("## 会话身份"),
        "身份块标题必须出现：{rendered}"
    );
    assert!(
        rendered.contains("agent_id: agent-7f3a"),
        "agent_id 实际取值必须逐字出现在正文：{rendered}"
    );
    assert!(
        rendered.contains("agent_name: 技术负责人"),
        "agent_name 实际取值必须逐字出现在正文：{rendered}"
    );
}

/// 取不到上下文就整块跳过，不塞「标题 + 空 body」
#[test]
fn empty_dialogue_block_is_skipped_entirely() {
    let bundle = ContextBundle::new()
        .with_scene("wake_gate")
        .with_recent_dialogue(&[], 3, None);
    let rendered = bundle.render();
    assert!(
        rendered.contains("## 当前场景"),
        "有内容的块必须出现：{rendered}"
    );
    assert!(
        !rendered.contains("## 最近对话"),
        "空块标题不得出现（不是标题 + 空 body）：{rendered}"
    );
    assert!(!bundle.render().is_empty());
}

/// 摘要预算 = 输入预算 × `share::SNIPPET_BP`（换容量就换预算，不是固定整数）
#[test]
fn snippet_budget_is_a_share_of_the_input_budget() {
    assert_eq!(bp_of(4_000, share::SNIPPET_BP), 160, "@4000 ⇒ 4%");
    assert_eq!(bp_of(128_000, share::SNIPPET_BP), 5_120, "@128K ⇒ 4%");
    assert_eq!(bp_of(200_000, share::SNIPPET_BP), 8_000, "@200K ⇒ 4%");
    // 块内派生：加进总和会把「同一块数据分几段写」重复计费
    assert_eq!(share::TOTAL_BP, share::BASIS);
}

/// 摘要截断按真实响应校准的 `chars_per_token` 折算，中英文同口径守住预算
#[test]
fn snippet_truncation_counts_tokens_not_chars() {
    let cjk = "缓".repeat((160.0 * crate::pkg::tokens::chars_per_token()) as usize + 100);
    let cut = truncate_to_tokens(&cjk, 160, "");
    assert!(estimate_tokens(&cut) <= 160, "CJK 截断后必须守住预算");
    assert!(cut.chars().count() < cjk.chars().count(), "超预算必须被截");

    let latin = "a".repeat(2_000);
    let cut = truncate_to_tokens(&latin, 160, "");
    assert!(estimate_tokens(&cut) <= 160, "拉丁截断后必须守住预算");
    assert!(
        cut.chars().count() < latin.chars().count(),
        "超预算必须被截"
    );
}

/// 注册序即渲染序，两次调用逐字节相等
#[test]
fn render_is_deterministic_and_follows_registration_order() {
    let build = || {
        let mut bundle = ContextBundle::new()
            .with_identity("a-1", "n-1")
            .with_scene("intent_gate");
        bundle.push("附加块", "正文".to_string());
        bundle
    };
    let first = build().render();
    let second = build().render();
    assert_eq!(first, second, "同一组输入必须逐字节同输出");
    let identity_at = first.find("## 会话身份").expect("身份块");
    let scene_at = first.find("## 当前场景").expect("场景块");
    let extra_at = first.find("## 附加块").expect("附加块");
    assert!(
        identity_at < scene_at && scene_at < extra_at,
        "渲染序必须等于注册序：{first}"
    );
}

/// 全部块都空 ⇒ 渲染为空串（调用方可据此判「没东西可带」）
#[test]
fn all_empty_blocks_render_empty() {
    let bundle = ContextBundle::new().with_identity("", "").with_scene("");
    assert_eq!(bundle.render(), "", "全空块必须渲染成空串");
}

/// 反例：全空格正文的块同样被跳过；非空块照常出现
#[test]
fn whitespace_only_block_is_skipped_like_empty() {
    let mut bundle = ContextBundle::new().with_scene("wake_gate");
    bundle.push("空白块", "   \n  ".to_string());
    let rendered = bundle.render();
    assert!(rendered.contains("## 当前场景"));
    assert!(
        !rendered.contains("## 空白块"),
        "全空白正文不得产出块：{rendered}"
    );
}
