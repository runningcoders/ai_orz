//! tests 单元测试（拆分自 awakening.rs）
//!
//! 文件瘦身：原 2227 行 → 1500 行，测试体 727 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

// ==================== awaken 集成测试 ====================

use crate::models::agent::{Agent, AgentPo};

use super::truncate_reason;

/// Awaken 场景**绑定即权限**：Agent 绑定的工具全量注入，不按 tag 裁剪。
///
/// 护栏意义：曾按 tag 裁掉管理面工具，导致招聘官在思考循环里拿不到管理工具，
/// 连创建/上下架 Agent 都做不到；前台看到技能管理指令却调不到工具。
/// 这里锁死「招聘官与业务 Agent 都拿到自己绑定的全部工具」。
#[test]
fn build_scene_tool_descriptors_keeps_all_bound_tools_on_awaken() {
    use super::build_scene_tool_descriptors;
    use crate::models::tool::{Tool, ToolPo};
    use common::enums::{ThinkingScene, ToolProtocol};

    let tool = |name: &str, tags: &[&str]| {
        Tool::from_po_for_management(ToolPo::new(
            name.to_string(),
            name.to_string(),
            String::new(),
            ToolProtocol::Builtin,
            serde_json::Value::Null,
            None,
            tags.iter().map(|t| t.to_string()).collect(),
            None,
        ))
    };
    let build_agent = |role: &str| {
        Agent::from_po_with_tools(
            AgentPo::new(
                role.to_string(),
                vec![role.to_string()],
                String::new(),
                Vec::new(),
                String::new(),
                String::new(),
                "test".to_string(),
            ),
            vec![
                tool("create_agent", &["agent_management", "hr_specialist"]),
                tool("create_skill", &["skill_management"]),
                tool("search_memory", &["memory"]),
            ],
        )
    };
    let names = |agent: &Agent| -> Vec<String> {
        build_scene_tool_descriptors(agent, ThinkingScene::Awaken)
            .into_iter()
            .map(|d| d.name)
            .collect()
    };

    // 招聘官：管理工具必须都在
    let hr_tools = names(&build_agent("hr_specialist"));
    assert!(hr_tools.contains(&"create_agent".to_string()));
    assert!(hr_tools.contains(&"create_skill".to_string()));
    assert!(hr_tools.contains(&"search_memory".to_string()));

    // 业务 Agent：绑了什么就给什么，不再按 tag 裁剪
    let business_tools = names(&build_agent("reception"));
    assert!(business_tools.contains(&"create_agent".to_string()));
    assert!(business_tools.contains(&"create_skill".to_string()));
    assert!(business_tools.contains(&"search_memory".to_string()));

    // 内部循环场景仍按白名单收敛（安全护栏不回归）
    let compact_agent = build_agent("reception");
    let compact_tools: Vec<String> =
        build_scene_tool_descriptors(&compact_agent, ThinkingScene::Compact)
            .into_iter()
            .map(|d| d.name)
            .collect();
    assert_eq!(compact_tools, vec!["search_memory".to_string()]);
}

/// Reflex 场景只把白名单内工具拼进传给大脑的 ToolDescriptor 集合：
/// 白名单外工具即便绑定在 Agent 上也不下发，省掉 Prompt / schema 体积。
/// 特别是 skill_management 单独出现的读 / 删 / 卸载工具不能混进来；
/// create_skill / update_skill 因带 self_evolution 才是写回技能的最小集。
/// ontology 读认知面（图谱 + 本体只读）要下发供大脑提升认知，纯 ontology_management
/// 写治理面（create/update/retire class 等）即便绑定也必须挡住。
#[test]
fn build_scene_tool_descriptors_drops_non_whitelisted_tools_on_reflex() {
    use super::build_scene_tool_descriptors;
    use crate::models::tool::{Tool, ToolPo};
    use common::enums::{ThinkingScene, ToolProtocol};

    let tool = |name: &str, tags: &[&str]| {
        Tool::from_po_for_management(ToolPo::new(
            name.to_string(),
            name.to_string(),
            String::new(),
            ToolProtocol::Builtin,
            serde_json::Value::Null,
            None,
            tags.iter().map(|t| t.to_string()).collect(),
            None,
        ))
    };
    let agent = Agent::from_po_with_tools(
        AgentPo::new(
            "reflex".to_string(),
            vec!["reflex".to_string()],
            String::new(),
            Vec::new(),
            String::new(),
            String::new(),
            "test".to_string(),
        ),
        vec![
            tool("fs_write", &["fs"]),
            tool("create_skill", &["skill_management", "self_evolution"]),
            tool("get_skill", &["skill_management", "neural"]),
            tool("delete_skill", &["skill_management"]),
            tool("send_message", &["messaging"]),
            tool("search_memory", &["neural"]),
            tool("get_knowledge_graph", &["memory", "ontology"]),
            tool(
                "list_ontology_classes",
                &["ontology_management", "ontology"],
            ),
            tool("create_ontology_class", &["ontology_management"]),
        ],
    );
    let names: Vec<String> = build_scene_tool_descriptors(&agent, ThinkingScene::Reflex)
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(
        names,
        vec![
            "fs_write".to_string(),
            "create_skill".to_string(),
            "get_skill".to_string(),
            "search_memory".to_string(),
            "get_knowledge_graph".to_string(),
            "list_ontology_classes".to_string(),
        ]
    );
}

#[test]
fn truncate_reason_respects_limit_and_trims() {
    // 长文本：超过上限应被截断并追加 "..."
    let long = "x".repeat(500);
    let out = truncate_reason(&long, 200);
    assert!(out.ends_with("..."), "应追加省略号: {out}");
    assert_eq!(out.chars().count(), 203, "200 字符 + 3 点");

    // 短文本：不超过上限原样返回（含两端空白被 trim）
    let short = "  hello world  ";
    assert_eq!(truncate_reason(short, 200), "hello world");

    // 边界：恰好等于上限不截断
    let exact = "a".repeat(200);
    assert_eq!(truncate_reason(&exact, 200), exact);

    // Unicode：按字符而非字节截断，避免截断到多字节中间
    let uni = "中".repeat(300);
    let out_uni = truncate_reason(&uni, 200);
    assert_eq!(out_uni.chars().count(), 203);
    assert!(out_uni.ends_with("..."));
}

#[test]
fn thinking_scene_tool_whitelist() {
    use common::enums::ThinkingScene;

    let scene = ThinkingScene::IntentAnalyze;

    // 允许：工具名 tag 包含 vector_search / query_memory / search / analyze
    let allowed_tags: Vec<String> = vec![
        "vector_search".into(),
        "query_memory".into(),
        "search_memory".into(),
        "analyze_text".into(),
    ];
    for tag in allowed_tags {
        assert!(
            scene.is_tool_allowed(&[tag]),
            "tag should be allowed in IntentAnalyze scene"
        );
    }

    // 禁止：工具名 tag 包含 shell_exec / lark_push
    let forbidden_tags: Vec<String> = vec![
        "shell_exec".into(),
        "lark_push".into(),
        "send_message".into(),
    ];
    for tag in forbidden_tags {
        assert!(
            !scene.is_tool_allowed(&[tag]),
            "tag should be forbidden in IntentAnalyze scene"
        );
    }
}

mod vision_resource_tests {
    // 本 mod 嵌在测试文件内，super 是「测试文件顶层」而非 awakening 模块，
    // 因此要显式从 awakening 导入这两个私有 helper
    use super::super::image_part_admission;
    use crate::models::message::classify_resource_ref_ids;

    // ============================================================
    // 资源引用收集 / 图像准入（vision 携带机制的第二组用例）
    // ============================================================

    #[test]
    fn collect_refs_buckets_attachment_and_artifact() {
        let content = "看 [图](attachment:att_1) 和 [报告](artifact:art_2)，再 [图2](attachment:att_1) 与 [提及](user:u9)";
        let (atts, arts) = classify_resource_ref_ids(content);
        assert_eq!(atts, vec!["att_1".to_string()]);
        assert_eq!(arts, vec!["art_2".to_string()]);
    }

    #[test]
    fn collect_refs_empty_for_plain_text() {
        let (atts, arts) = classify_resource_ref_ids("纯文本无引用");
        assert!(atts.is_empty());
        assert!(arts.is_empty());
    }

    #[test]
    fn image_admission_accepts_within_limits() {
        // 命中白名单时返回归一后的规范 MIME，发送侧不得再使用别名 / 大写
        assert_eq!(image_part_admission("image/png", 1024, 0), Ok("image/png"));
        assert_eq!(
            image_part_admission("image/jpeg", common::mime::MAX_VISION_IMAGE_BYTES, 3),
            Ok("image/jpeg")
        );
        assert_eq!(image_part_admission("image/jpg", 1024, 0), Ok("image/jpeg"));
    }

    #[test]
    fn image_admission_degrades_beyond_limits() {
        // 非视觉白名单 / 超单图上限 / 超单条上限 —— 均降级占位不中断
        assert!(image_part_admission("application/pdf", 100, 0).is_err());
        assert!(image_part_admission("image/svg+xml", 100, 0).is_err());
        assert!(image_part_admission("image/bmp", 100, 0).is_err());
        assert!(
            image_part_admission("image/png", common::mime::MAX_VISION_IMAGE_BYTES + 1, 0).is_err()
        );
        assert!(image_part_admission("image/png", 100, 4).is_err());
    }
}

mod attachment_resource_tests {
    use super::super::{attachment_resource_line, attachment_resource_line_with_body};
    use crate::models::attachment::AttachmentPo;
    use common::enums::FileType;

    fn make_po(description: &str) -> AttachmentPo {
        make_po_typed(description, FileType::Image, "")
    }

    fn make_po_typed(description: &str, file_type: FileType, source: &str) -> AttachmentPo {
        let mut po = AttachmentPo::new(
            "att_1".to_string(),
            "截图.png".to_string(),
            "stored_1.png".to_string(),
            "u1/stored_1.png".to_string(),
            "image/png".to_string(),
            file_type,
            125_952,
            "user_upload".to_string(),
            "u1".to_string(),
            "u1".to_string(),
        );
        po.description = description.to_string();
        po.description_source = source.to_string();
        po
    }

    /// 未记录摘要：行里只有「名称 + id + mime + 大小」，不带「摘要：」字样。
    ///
    /// 这个分支是模型判断「要不要调 `save_attachment_description`」的依据：
    /// 若把空串也渲染成「摘要：」，模型会误以为已识别过而跳过写入。
    #[test]
    fn attachment_line_without_description_has_no_summary_marker() {
        let line = attachment_resource_line(&make_po(""), "att_1");
        assert_eq!(
            line,
            "附件「截图.png」 (id: att_1) · image/png · 125952 字节"
        );
        assert!(!line.contains("摘要："));
    }

    /// 已记录摘要：行尾追加截断预览，模型可直接复用、无需额外查询。
    #[test]
    fn attachment_line_with_description_appends_summary() {
        let line = attachment_resource_line(&make_po("一张登录页面截图"), "att_1");
        assert_eq!(
            line,
            "附件「截图.png」 (id: att_1) · image/png · 125952 字节 · 摘要：一张登录页面截图"
        );
    }

    /// 超长摘要按 16 token 截断并加省略号（与产物行同一口径）。
    #[test]
    fn attachment_line_truncates_long_description() {
        let kept = (15.0 * crate::pkg::tokens::chars_per_token()).floor() as usize;
        let long = "很".repeat(kept + 40);
        let line = attachment_resource_line(&make_po(&long), "att_1");
        assert!(line.ends_with(&format!("摘要：{}…", "很".repeat(kept))));
        assert!(!line.contains(&"很".repeat(kept + 1)));
    }

    /// 空白字符只有 trim 后才判定为空，避免把「空格摘要」当作已识别。
    #[test]
    fn attachment_line_treats_whitespace_description_as_empty() {
        let line = attachment_resource_line(&make_po("   \n "), "att_1");
        assert!(!line.contains("摘要："));
    }

    /// 音频 + asr 转写：注入完整转写全文（不截断），并明确标注避免重复听写。
    #[test]
    fn attachment_line_injects_full_asr_transcript_without_truncation() {
        let full =
            "你好，这是一段完整的语音转写，超过六十四字也不应被截断，因为它是事实源。".repeat(8);
        let line = attachment_resource_line(&make_po_typed(&full, FileType::Audio, "asr"), "att_1");
        assert!(line.contains("语音转写全文"));
        assert!(line.contains(&full));
        assert!(!line.contains("摘要："));
    }

    /// 音频但非 asr 来源（如 tts 朗读文本）仍走普通 16 token 截断，不冒充转写。
    #[test]
    fn attachment_line_keeps_truncation_for_non_asr_audio() {
        let kept = (15.0 * crate::pkg::tokens::chars_per_token()).floor() as usize;
        let long = "很".repeat(kept + 40);
        let line = attachment_resource_line(&make_po_typed(&long, FileType::Audio, "tts"), "att_1");
        assert!(line.contains("摘要："));
        assert!(line.ends_with(&format!("摘要：{}…", "很".repeat(kept))));
    }

    /// 平台转写：正文已含全文 → 资源行只给「见正文」轻提示，不重复注入全文。
    #[test]
    fn attachment_line_skips_full_transcript_already_in_body() {
        let transcript = "你好，这是平台转写的全文，已经出现在消息正文里了。";
        let po = make_po_typed(transcript, FileType::Audio, "asr");
        let body = format!("[语音转写] {transcript}");
        let line = attachment_resource_line_with_body(&po, "att_1", &body);
        assert!(line.contains("转写见消息正文"));
        assert!(!line.contains("语音转写全文"));
        assert!(!line.contains(transcript));
    }

    /// 听写转写：正文没有全文 → 资源行仍注入全文（去重不能误伤这条路径）。
    #[test]
    fn attachment_line_injects_full_transcript_when_body_lacks_it() {
        let transcript = "你好，这是耳朵听写出来的全文，正文里并没有。";
        let po = make_po_typed(transcript, FileType::Audio, "asr");
        let line = attachment_resource_line_with_body(&po, "att_1", "[语音] 音频引用");
        assert!(line.contains(transcript));
        assert!(!line.contains("转写见消息正文"));
    }

    /// description 划区后：只注入转写段，人工说明不外泄到 prompt。
    #[test]
    fn attachment_line_injects_only_transcript_section_not_human_text() {
        let transcript = "你好，这是耳朵听到的转写全文。";
        let po = make_po_typed(
            &format!("人工说明不要外泄\n\n[语音转写] {transcript}"),
            FileType::Audio,
            "asr",
        );
        let line = attachment_resource_line(&po, "att_1");
        assert!(line.contains(&format!("语音转写全文：{transcript}")));
        assert!(!line.contains("人工说明不要外泄"));
    }
}

// ==================== 消息链窗口选择 ====================

mod message_thread_selection {
    use super::super::select_thread_items_with_keep;
    use crate::models::message::MessagePo;
    use common::enums::MessageStatus;

    /// 老链路固定保留 6 条；新链路按配置传入，这里用 6 复刻同一口径。
    fn select_thread_items(
        head: Option<MessagePo>,
        recent_desc: Vec<MessagePo>,
        anchor: &MessagePo,
    ) -> Vec<String> {
        select_thread_items_with_keep(head, recent_desc, anchor, 6)
    }

    fn po(id: &str, created_at: i64) -> MessagePo {
        MessagePo {
            id: id.to_string(),
            created_at,
            ..Default::default()
        }
    }

    fn ids(items: &[String]) -> Vec<String> {
        items
            .iter()
            .map(|item| {
                // to_prompt 里的消息 ID 是 `id` 原文，取第一段 `【消息ID】...`
                item.lines()
                    .find(|line| line.contains("消息 ID") || line.contains("消息ID"))
                    .unwrap_or(item)
                    .to_string()
            })
            .collect()
    }

    /// 长链必须保留**最近** 6 条，而不是最早 6 条（旧 ASC+LIMIT 的缺陷）。
    #[test]
    fn long_chain_keeps_most_recent_six_in_ascending_order() {
        let head = po("root", 0);
        // DESC：m9(99) → m0(90)
        let recent_desc: Vec<_> = (0..10)
            .rev()
            .map(|i| po(&format!("m{i}"), 90 + i))
            .collect();
        let anchor = po("anchor", 100);
        let items = select_thread_items(Some(head), recent_desc, &anchor);

        assert_eq!(items.len(), 7, "链头 + 最近 6 条");
        assert!(items[0].contains("root"), "链头最先");
        for (idx, expect) in ["m4", "m5", "m6", "m7", "m8", "m9"].iter().enumerate() {
            assert!(
                items[idx + 1].contains(expect),
                "第 {} 条应为 {expect}，实际 {}",
                idx + 1,
                items[idx + 1]
            );
        }
    }

    /// 锚点之后的消息（含同毫秒 id 更大者）必须剔除，只允许更早的同毫秒消息。
    #[test]
    fn messages_after_anchor_are_excluded_same_ms_by_id() {
        let head = po("root", 0);
        let after_same_ms = po("zzz", 100);
        let before_same_ms = po("aaa", 100);
        let recent_desc = vec![after_same_ms, before_same_ms, po("m0", 90)];
        let anchor = po("anchor", 100);

        let items = select_thread_items(Some(head), recent_desc, &anchor);
        assert_eq!(items.len(), 3, "链头 + aaa + m0");
        assert!(!items.iter().any(|i| i.contains("zzz")), "锚点之后必须剔除");
        assert!(
            items.iter().any(|i| i.contains("aaa")),
            "同毫秒更早的应保留"
        );
    }

    /// 当前消息自身与已撤回消息不进入上下文。
    #[test]
    fn anchor_and_recalled_messages_are_excluded() {
        let head = po("root", 0);
        let mut recalled = po("m1", 91);
        recalled.status = MessageStatus::Recalled;
        let recent_desc = vec![po("anchor", 100), recalled, po("m2", 92)];
        let anchor = po("anchor", 100);

        let items = select_thread_items(Some(head), recent_desc, &anchor);
        assert_eq!(items.len(), 2, "链头 + m2");
        assert!(!items.iter().any(|i| i.contains("m1")));
        assert!(!items.iter().any(|i| i.contains("anchor")));
    }

    /// 链头已落入尾部窗口时去重，不允许同一 id 出现两次。
    #[test]
    fn head_is_deduplicated_when_present_in_tail() {
        let head = po("root", 10);
        let recent_desc = vec![po("m2", 92), po("m1", 91), po("root", 10)];
        let anchor = po("anchor", 100);
        let items = select_thread_items(Some(head), recent_desc, &anchor);
        assert_eq!(items.len(), 3);
        assert_eq!(ids(&items).iter().filter(|i| i.contains("root")).count(), 1);
    }
}

// ==================== 前序消息统一取数（正常唤醒） ====================

mod prior_message_selection {
    use super::super::{
        build_prior_message_query, select_conversation_items, select_thread_items_with_keep,
    };
    use crate::models::message::{Message, MessagePo};
    use common::enums::MessageStatus;

    fn po(id: &str, created_at: i64) -> MessagePo {
        MessagePo {
            id: id.to_string(),
            created_at,
            ..Default::default()
        }
    }

    /// 会话分支必须保留最近 N 条且时间正序，oldest 指向窗口最早一条。
    #[test]
    fn conversation_window_keeps_recent_n_in_ascending_order() {
        let anchor = po("anchor", 100);
        let desc: Vec<_> = (0..10)
            .rev()
            .map(|i| po(&format!("m{i}"), 90 + i))
            .collect();
        let (items, oldest) = select_conversation_items(desc, &anchor, 4);
        assert_eq!(items.len(), 4);
        assert!(items[0].contains("m6"), "窗口最早一条");
        assert!(items[3].contains("m9"), "窗口最近一条");
        assert_eq!(oldest, Some(96));
    }

    /// 锚点自身、晚于锚点的消息与已撤回消息都不进窗口。
    #[test]
    fn conversation_window_excludes_anchor_future_and_recalled() {
        let anchor = po("anchor", 100);
        let mut recalled = po("recalled", 98);
        recalled.status = MessageStatus::Recalled;
        let desc = vec![
            po("future", 101),
            po("same_late", 100),
            recalled,
            po("m0", 90),
        ];
        let (items, _) = select_conversation_items(desc, &anchor, 6);
        assert_eq!(items.len(), 1);
        assert!(items[0].contains("m0"));
    }

    /// 同毫秒按 id 裁定先后，重复 id 只留一条。
    #[test]
    fn conversation_window_dedups_and_sorts_same_ms_by_id() {
        let anchor = po("anchor", 100);
        let desc = vec![po("zz", 100), po("aa", 100), po("m0", 99), po("m0", 99)];
        let (items, _) = select_conversation_items(desc, &anchor, 6);
        assert_eq!(items.len(), 2);
        assert!(items[0].contains("m0"));
        assert!(items[1].contains("aa"), "aa < anchor，zz > anchor");
    }

    #[test]
    fn query_chat_id_scope_is_narrowest() {
        let mut p = po("anchor", 100);
        p.chat_id = Some("oc_1".to_string());
        p.project_id = Some("proj".to_string());
        // 群聊里各成员 root_user_id 不同，叠加身份过滤会切掉他人发言
        p.root_user_id = "user_1".to_string();
        p.from_id = "user_1".to_string();
        p.to_id = "agent_a".to_string();
        let q = build_prior_message_query(&Message::from_po(p), "agent_a", 3, 7);
        assert_eq!(q.chat_id.as_deref(), Some("oc_1"));
        assert_eq!(q.project_id, None, "chat_id 命中后不再叠加 project 条件");
        assert_eq!(q.root_user_id, None, "chat_id 会话边界内不加归属用户过滤");
        assert_eq!(q.participants, None, "chat_id 会话边界内不加双向参与者过滤");
        assert_eq!(q.offset, Some(3));
        assert_eq!(q.limit, Some(7));
    }

    #[test]
    fn query_project_scope_uses_task_or_task_is_null() {
        let mut p = po("anchor", 100);
        p.organization_id = Some("org".to_string());
        p.project_id = Some("proj".to_string());
        p.root_user_id = "user_1".to_string();
        p.from_id = "user_1".to_string();
        p.to_id = "agent_a".to_string();
        let q = build_prior_message_query(&Message::from_po(p), "agent_a", 0, 7);
        assert_eq!(q.project_id.as_deref(), Some("proj"));
        assert!(q.task_id_is_null);
        assert_eq!(q.organization_id.as_deref(), Some("org"));
        assert_eq!(q.root_user_id.as_deref(), Some("user_1"));
        assert_eq!(
            q.participants,
            Some(vec!["agent_a".to_string(), "user_1".to_string()])
        );

        let mut p2 = po("anchor2", 100);
        p2.project_id = Some("proj".to_string());
        p2.task_id = Some("task".to_string());
        p2.root_user_id = "user_2".to_string();
        p2.from_id = "agent_a".to_string();
        p2.to_id = "agent_b".to_string();
        let q2 = build_prior_message_query(&Message::from_po(p2), "agent_a", 0, 7);
        assert_eq!(q2.task_id.as_deref(), Some("task"));
        assert!(!q2.task_id_is_null);
        // 发送方是当前 Agent 时对端取 to_id
        assert_eq!(q2.root_user_id.as_deref(), Some("user_2"));
        assert_eq!(
            q2.participants,
            Some(vec!["agent_a".to_string(), "agent_b".to_string()])
        );
    }

    #[test]
    fn query_default_scope_uses_default_project_root_user_and_participants() {
        let mut p = po("anchor", 100);
        p.root_user_id = "user_1".to_string();
        p.from_id = "user_1".to_string();
        p.to_id = "agent_a".to_string();
        let q = build_prior_message_query(&Message::from_po(p), "agent_a", 0, 7);
        assert_eq!(q.project_id.as_deref(), Some("__default__"));
        assert_eq!(q.root_user_id.as_deref(), Some("user_1"));
        assert_eq!(
            q.participants,
            Some(vec!["agent_a".to_string(), "user_1".to_string()])
        );

        // 发送方就是当前 Agent 时对端取 to_id
        let mut p2 = po("anchor2", 100);
        p2.from_id = "agent_a".to_string();
        p2.to_id = "user_1".to_string();
        let q2 = build_prior_message_query(&Message::from_po(p2), "agent_a", 0, 7);
        assert_eq!(
            q2.participants,
            Some(vec!["agent_a".to_string(), "user_1".to_string()])
        );
    }

    /// 被取消的前序消息在渲染时带〔用户已取消〕行首标记；未取消的不带。
    /// 两个选择出口（会话 / 链）共用同一标记出口。
    #[test]
    fn cancelled_prior_items_carry_marker_and_plain_ones_do_not() {
        let anchor = po("anchor", 100);
        let mut cancelled = po("cancelled", 95);
        cancelled.status = MessageStatus::Cancelled;
        let plain = po("m0", 90);

        // 入参是 DESC 顺序（最新在前）：cancelled(95) → plain(90)，输出为时间正序
        let desc = vec![cancelled.clone(), plain.clone()];
        let (conv_items, _) = select_conversation_items(desc, &anchor, 6);
        assert_eq!(conv_items.len(), 2);
        assert!(
            !conv_items[0].starts_with(crate::models::prompt_builder::CANCELLED_PRIOR_MARKER),
            "普通条目不得带标记：{}",
            conv_items[0]
        );
        assert!(
            conv_items[1].starts_with(crate::models::prompt_builder::CANCELLED_PRIOR_MARKER),
            "被取消条目必须以标记开头：{}",
            conv_items[1]
        );

        // 链出口：链头若是取消消息同样打标（链头原本不会被 Recalled 过滤掉的同款约束）
        let mut head = po("root", 0);
        head.status = MessageStatus::Cancelled;
        let items = select_thread_items_with_keep(Some(head), vec![cancelled], &anchor, 2);
        assert!(
            items[0].starts_with(crate::models::prompt_builder::CANCELLED_PRIOR_MARKER),
            "链头被取消也要带标记：{}",
            items[0]
        );
    }

    /// 链分支按显式 limit 保留链头 + N-1 条，不写死反射的 6 条。
    #[test]
    fn chain_branch_respects_explicit_limit() {
        let head = po("root", 0);
        let desc: Vec<_> = (0..10)
            .rev()
            .map(|i| po(&format!("m{i}"), 90 + i))
            .collect();
        let anchor = po("anchor", 100);
        let items = select_thread_items_with_keep(Some(head), desc, &anchor, 2);
        assert_eq!(items.len(), 3, "链头 + 2 条");
        assert!(items[0].contains("root"));
        assert!(items[1].contains("m8"));
    }
}
