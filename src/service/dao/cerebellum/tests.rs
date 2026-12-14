//! 决策协议映射契约测试
//!
//! 这里的断言守的是「业务契约 ↔ wire DTO」的唯一翻译层。三类雷都在本模块：
//! 1. `Presence` 误带 `criteria` ⇒ 协议判非法 ⇒ **整批**请求 400（多场景同批时连坐）；
//! 2. 答案三型映射丢失概率分布 / 置信度 ⇒ 策略侧再也拿不回来；
//! 3. 无视觉时漏剥 `image_url` ⇒ 图片 base64 被打到不认它的端点。

use super::*;
use crate::pkg::policy::{DecisionRequest, DecisionValue, QuestionSpec};
use common::api::cerebellum::{CerebellumAnswer, QuestionCriteria, QuestionType};
use serde_json::json;
use std::collections::BTreeMap;

fn request(questions: BTreeMap<String, QuestionSpec>) -> DecisionRequest {
    DecisionRequest {
        scene: "test",
        state: json!({ "k": "v" }),
        questions,
        timeout_ms: None,
    }
}

/// `Presence` **绝不允许**映射出 `criteria`
///
/// ⚠️ 这条守的是整批失败：protocol 里 noul 带 criteria 是非法请求，
/// 而 client 侧「任一题不合法 ⇒ 整批 ConfigInvalid」，多场景同批时
/// 一个写错的 Presence 会把同批其它场景一起打挂。
#[test]
fn presence_never_carries_criteria() {
    let req = request(BTreeMap::from([(
        "q".to_string(),
        QuestionSpec::Presence {
            instructions: "是否相关".to_string(),
        },
    )]));

    let (state, questions) = to_wire_request(req);
    assert_eq!(state, json!({ "k": "v" }), "state 必须原样透传");

    let q = questions.get("q").expect("题 id 必须保留");
    assert_eq!(q.question_type, QuestionType::Noul);
    assert!(q.criteria.is_none(), "noul 带 criteria 会让整批请求失败");
    assert!(
        q.validate().is_ok(),
        "映射产物必须直接通过协议校验，否则发送即失败"
    );
}

/// `Pick` / `Grade` 的题型与判据形态一一对应，且产物自带合法性
#[test]
fn pick_and_grade_map_to_choice_and_score() {
    let options = BTreeMap::from([
        ("a".to_string(), "选项 A".to_string()),
        ("b".to_string(), "选项 B".to_string()),
    ]);
    let req = request(BTreeMap::from([
        (
            "pick_q".to_string(),
            QuestionSpec::Pick {
                instructions: "选一个".to_string(),
                options: options.clone(),
            },
        ),
        (
            "grade_q".to_string(),
            QuestionSpec::Grade {
                instructions: "打几级".to_string(),
                levels: vec!["低".to_string(), "中".to_string(), "高".to_string()],
            },
        ),
    ]));

    let (_, questions) = to_wire_request(req);

    let pick = questions.get("pick_q").expect("pick 题必须保留");
    assert_eq!(pick.question_type, QuestionType::Choice);
    assert_eq!(
        pick.criteria,
        Some(QuestionCriteria::Choices(options)),
        "选项键值必须原样搬运——选项 id 是策略侧认的标识，不能被改写"
    );
    assert!(pick.validate().is_ok());

    let grade = questions.get("grade_q").expect("grade 题必须保留");
    assert_eq!(grade.question_type, QuestionType::Score);
    assert_eq!(
        grade.criteria,
        Some(QuestionCriteria::Levels(vec![
            "低".to_string(),
            "中".to_string(),
            "高".to_string()
        ])),
        "等级顺序即语义（低→高），不可重排"
    );
    assert!(grade.validate().is_ok());
}

/// 协议答案 → 引擎结论：三型无损、置信度不丢
#[test]
fn answer_mapping_preserves_three_shapes() {
    let choice = CerebellumAnswer::Choice {
        choice: "cortex_needed".to_string(),
        confidence: 0.92,
        probabilities: BTreeMap::from([
            ("cortex_needed".to_string(), 0.92),
            ("trivial_direct".to_string(), 0.08),
        ]),
    };
    match to_decision_value(&choice) {
        DecisionValue::Pick {
            chosen,
            confidence,
            weights,
        } => {
            assert_eq!(chosen, "cortex_needed");
            assert!((confidence - 0.92).abs() < 1e-6);
            // 概率分布保留：策略侧可能要看「第二名」，丢了就再也拿不回来
            assert_eq!(weights.len(), 2);
        }
        other => panic!("choice 必须映射为 Pick，实际 {:?}", other),
    }

    let score = CerebellumAnswer::Score {
        score: 3.4,
        probabilities: BTreeMap::new(),
        legend: BTreeMap::from([("0".to_string(), "低".to_string())]),
        confidence: 0.7,
    };
    match to_decision_value(&score) {
        DecisionValue::Grade { score, confidence } => {
            assert!((score - 3.4).abs() < 1e-6);
            assert!((confidence - 0.7).abs() < 1e-6);
        }
        other => panic!("score 必须映射为 Grade，实际 {:?}", other),
    }

    let noul = CerebellumAnswer::Noul { noul: 0.83 };
    match to_decision_value(&noul) {
        // noul 没有 confidence：绝不能在这里凭空补一个 1.0 或 0.0，
        // 那会让「0~1 概率」被误当成「带置信度的二值判断」
        DecisionValue::Presence { value } => assert!((value - 0.83).abs() < 1e-6),
        other => panic!("noul 必须映射为 Presence，实际 {:?}", other),
    }
}

// ==================== 视觉降级（报文形态） ====================

#[test]
fn vision_downgrade_strips_image_parts_and_keeps_text() {
    let state = json!([
        {"type": "text", "text": "当前态势"},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,BBBB"}}
    ]);
    let (state, dropped) = strip_image_parts(state);
    assert_eq!(dropped, 2);
    let parts = state.as_array().expect("降级后仍是 content parts");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["type"], json!("text"));
    let text = parts[0]["text"].as_str().unwrap();
    assert!(text.starts_with("当前态势"), "原判据必须保留");
    assert!(text.contains("共 2 张未展示"), "模型应感知到有图片被跳过");
    assert!(!text.contains("base64"), "trace 化正文不得残留 base64");
}

#[test]
fn vision_downgrade_leaves_text_only_state_untouched() {
    let original = json!({"context": "纯文本状态"});
    let (state, dropped) = strip_image_parts(original.clone());
    assert_eq!(dropped, 0);
    assert_eq!(state, original, "无图 state 不得被改写");

    let parts = json!([{"type": "text", "text": "现状"}]);
    let (state, dropped) = strip_image_parts(parts.clone());
    assert_eq!(dropped, 0);
    assert_eq!(state, parts);
}

#[test]
fn vision_downgrade_turns_image_only_state_into_placeholder() {
    let state = json!([
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
    ]);
    let (state, dropped) = strip_image_parts(state);
    assert_eq!(dropped, 1);
    let text = state.as_str().expect("只剩图片时降级为占位文本");
    assert!(text.contains("共 1 张未展示"));
}
