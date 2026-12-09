//! tests 单元测试（拆分自 llm_schema.rs，拆分前 969 行）
//!
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 本模块为手工拆分：`tools/split_inline_tests.py` 要求文件以配平 `}` 结尾，
//! 而 llm_schema.rs 末尾已有 `mod wire_name_tests;` 的 path 声明，故按同一手法手工拆。

use super::*;
use schemars::JsonSchema;

#[derive(JsonSchema)]
#[allow(dead_code)]
enum Status {
    /// 待审批
    Pending,
    /// 已批准生效
    Active,
}

#[derive(JsonSchema)]
#[allow(dead_code)]
struct Probe {
    /// 按状态过滤
    status: Option<Status>,
    /// 必填枚举
    required_status: Status,
    /// 按申请人过滤
    agent_id: Option<String>,
}

#[test]
fn 可选枚举折叠为属性层可见的_type_与_enum() {
    let schema = schema_for_llm::<Probe>();
    let status = &schema["properties"]["status"];
    assert_eq!(status["type"], serde_json::json!(["string", "null"]));
    assert_eq!(
        status["enum"],
        serde_json::json!(["Pending", "Active", null])
    );
    assert!(status["description"].as_str().unwrap().contains("待审批"));
}

#[test]
fn 折叠后不再残留_anyof_oneof_ref() {
    let schema = schema_for_llm::<Probe>();
    // 复用与折叠规则同源的判定，避免测试自己另写一套而漂移
    assert!(
        unflattened_positions(&schema).is_empty(),
        "{:?}",
        unflattened_positions(&schema)
    );
}

#[test]
fn 必填枚举不带_null() {
    let schema = schema_for_llm::<Probe>();
    let s = &schema["properties"]["required_status"];
    assert_eq!(s["type"], serde_json::json!("string"));
    assert_eq!(s["enum"], serde_json::json!(["Pending", "Active"]));
}

#[test]
fn 可选基础类型保持原状() {
    let schema = schema_for_llm::<Probe>();
    assert_eq!(
        schema["properties"]["agent_id"]["type"],
        serde_json::json!(["string", "null"])
    );
}

#[test]
fn 折叠是幂等的() {
    let once = schema_for_llm::<Probe>();
    let twice = to_llm_schema(once.clone());
    assert_eq!(once, twice);
}

#[test]
fn 名为_type_的字段不会被误判成_schema_关键字() {
    let tricky = serde_json::json!({
        "type": "object",
        "properties": {
            "type": {"type": "string", "enum": ["env"], "description": "凭据类型"},
            "items": {"type": "string"}
        }
    });
    let out = to_llm_schema(tricky);
    assert_eq!(
        out["properties"]["type"]["enum"],
        serde_json::json!(["env"])
    );
    assert_eq!(
        out["properties"]["items"]["type"],
        serde_json::json!("string")
    );
}

#[test]
fn 真实授权查询请求_折叠后取值词表在属性层可见() {
    let schema = schema_for_llm::<crate::api::tool::AuthorizationQueryRequest>();
    assert!(
        unflattened_positions(&schema).is_empty(),
        "{:?}",
        unflattened_positions(&schema)
    );
    let status = &schema["properties"]["status"];
    assert_eq!(status["type"], serde_json::json!(["string", "null"]));
    // 六个状态全部在属性层列出，且补了 null 保证「不传/传 null」仍合法
    assert_eq!(
        status["enum"],
        serde_json::json!([
            "Pending", "Active", "Expired", "Revoked", "Rejected", "Consumed", null
        ])
    );
    assert!(status["description"].as_str().unwrap().contains("Pending"));
}

#[test]
fn 非两分支或非可空的_anyof_不动_避免破坏语义() {
    let src = serde_json::json!({
        "anyOf": [{"type": "string"}, {"type": "integer"}, {"type": "null"}]
    });
    assert_eq!(to_llm_schema(src.clone()), src);
}

// ==================== $ref 内联（出站侧）====================

/// 真实 MCP 工具 `add_transaction` 的 inputSchema（2026-10-18 从运行库抓取，
/// 已裁掉与问题无关的字段）。
///
/// 这份夹具的价值在于它**不是**事后编出来的：`location` 的
/// `anyOf:[{$ref},{type:null}]` 让模型把 `"null"` 当值传了 7 次，
/// `LocationInfo` 的 9 个键一个都没到，而 MCP server 侧宽松接受 ⇒
/// 状态 Completed、日志零报错。
fn add_transaction_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "title": "add_transaction",
        "properties": {
            "txn_type": {
                "type": "string",
                "enum": ["expense", "income", "transfer"],
                "title": "Txn Type"
            },
            "amount": {"type": "string", "title": "Amount"},
            "tags": {
                "anyOf": [{"type": "array", "items": {"type": "string"}}, {"type": "null"}],
                "default": null
            },
            "location": {
                "anyOf": [{"$ref": "#/$defs/LocationInfo"}, {"type": "null"}],
                "default": null
            }
        },
        "required": ["txn_type", "amount"],
        "$defs": {
            "LocationInfo": {
                "type": "object",
                "title": "LocationInfo",
                "description": "地点信息结构体。全键 Optional，整体 None=无地点。",
                "properties": {
                    "name": {"anyOf": [{"type": "string", "maxLength": 128}, {"type": "null"}], "default": null},
                    "addr": {"anyOf": [{"type": "string", "maxLength": 256}, {"type": "null"}], "default": null},
                    "city": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                    "point": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                    "poi_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                    "adcode": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                    "biz": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                    "raw": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                    "type": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null}
                }
            }
        }
    })
}

#[test]
fn 可空引用对象_内联后嵌套字段在属性层可见() {
    let out = to_llm_schema(add_transaction_schema());
    let location = &out["properties"]["location"];
    // 关键防线：折叠后必须是「可空对象」，绝不能退化成「只能填 null」
    assert_eq!(location["type"], serde_json::json!(["object", "null"]));
    for key in [
        "name", "addr", "city", "point", "poi_id", "adcode", "biz", "raw",
    ] {
        assert_eq!(
            location["properties"][key]["type"],
            serde_json::json!(["string", "null"]),
            "location.{key} 必须在属性层可见且保持可空"
        );
    }
    // 全展开后 $defs 已被丢弃
    assert!(out.get("$defs").is_none());
}

#[test]
fn 外部_mcp_schema_收敛后无未收敛位置() {
    let out = to_llm_schema(add_transaction_schema());
    let gaps = unflattened_positions(&out);
    assert!(gaps.is_empty(), "{gaps:?}");
}

#[test]
fn 内联加折叠是幂等的() {
    let once = to_llm_schema(add_transaction_schema());
    let twice = to_llm_schema(once.clone());
    assert_eq!(once, twice);
}

#[test]
fn 目标缺失的_ref_不得反推成_null_类型() {
    let src = serde_json::json!({
        "properties": {
            "location": {"anyOf": [{"$ref": "#/$defs/Missing"}, {"type": "null"}]}
        },
        "$defs": {"LocationInfo": {"type": "object"}}
    });
    let out = to_llm_schema(src);
    let location = &out["properties"]["location"];
    assert!(
        location["type"].is_null(),
        "未知类型绝不许写成 type:[\"null\"]，实际为 {}",
        location["type"]
    );
    assert_eq!(location["$ref"], serde_json::json!("#/$defs/Missing"));
}

#[test]
fn 自引用_schema_不死循环_保留_defs_兜底() {
    let src = serde_json::json!({
        "properties": {"node": {"$ref": "#/$defs/Node"}},
        "$defs": {
            "Node": {
                "type": "object",
                "properties": {"child": {"$ref": "#/$defs/Node"}}
            }
        }
    });
    let out = to_llm_schema(src);
    // 外层照常展开
    assert_eq!(
        out["properties"]["node"]["type"],
        serde_json::json!("object")
    );
    // 内层的环保留 $ref，$defs 随之保留以免成为悬空指针
    assert_eq!(
        out["properties"]["node"]["properties"]["child"]["$ref"],
        serde_json::json!("#/$defs/Node")
    );
    assert!(out["$defs"]["Node"].is_object());
}

// ==================== 调用附注 `internal_intent` ====================

/// schema description 是**模型真正看的那句**（`additionalProperties: false` 的内置工具
/// 全靠它教育模型怎么写附注）。锁死两条判据：①是第一人称口语体、②不再有长度上限措辞。
#[test]
fn call_intent_description_is_first_person_and_has_no_length_cap() {
    let mut schema = serde_json::json!({"type": "object", "properties": {}});
    inject_call_intent(&mut schema);
    let desc = schema["properties"][CALL_INTENT_KEY]["description"]
        .as_str()
        .expect("description 必须是字符串");

    assert!(desc.contains("第一人称"), "须明确要求第一人称: {desc}");
    assert!(desc.contains("口语化"), "须明确要求口语化: {desc}");
    assert!(
        desc.contains("语音口播"),
        "须说明它会被念出来（这是改口语的动因）: {desc}"
    );
    assert!(
        !desc.contains("120"),
        "不得再出现任何长度上限措辞（已删代码截断，留着会诱导模型自我审查）: {desc}"
    );
    assert!(
        !desc.contains('…') && !desc.contains("省略"),
        "不得提示截断/省略: {desc}"
    );
}

#[test]
fn inject_call_intent_adds_property_idempotently() {
    let mut schema = serde_json::json!({
        "type": "object",
        "properties": {"path": {"type": "string"}},
        "additionalProperties": false
    });
    inject_call_intent(&mut schema);
    inject_call_intent(&mut schema);
    let props = schema["properties"].as_object().unwrap();
    assert!(props.contains_key(CALL_INTENT_KEY));
    assert_eq!(props["path"]["type"], serde_json::json!("string"));
    // 幂等：重复注入不得覆盖或复制
    assert_eq!(
        props.keys().filter(|k| *k == CALL_INTENT_KEY).count(),
        1,
        "重复注入只保留一个"
    );
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
}

#[test]
fn inject_call_intent_repairs_missing_root_shape() {
    // 空 schema（无参工具写成 {}）也必须能承载附注
    let mut schema = serde_json::json!({});
    inject_call_intent(&mut schema);
    assert_eq!(schema["type"], serde_json::json!("object"));
    assert!(schema["properties"][CALL_INTENT_KEY].is_object());
}

#[test]
fn take_call_intent_removes_key_and_returns_text() {
    let mut args = serde_json::json!({
        "path": "work/a.md",
        CALL_INTENT_KEY: "  核对上月订单总额  "
    });
    assert_eq!(
        take_call_intent(&mut args).as_deref(),
        Some("核对上月订单总额")
    );
    // 业务参数原样保留，附注不得泄漏给工具
    assert_eq!(args, serde_json::json!({"path": "work/a.md"}));
}

#[test]
fn take_call_intent_tolerates_missing_and_bad_shapes() {
    let mut no_intent = serde_json::json!({"path": "a"});
    assert_eq!(take_call_intent(&mut no_intent), None);

    let mut blank = serde_json::json!({CALL_INTENT_KEY: "   "});
    assert_eq!(take_call_intent(&mut blank), None);

    // 非字符串（模型偶发写成对象/数组）不能导致调用失败
    let mut obj_intent = serde_json::json!({CALL_INTENT_KEY: {"why": "x"}});
    assert_eq!(take_call_intent(&mut obj_intent), None);
    assert!(obj_intent.get(CALL_INTENT_KEY).is_none());

    // 非对象参数（null / 数组）直接放行
    let mut null_args = serde_json::Value::Null;
    assert_eq!(take_call_intent(&mut null_args), None);
}

/// 长附注**原样完整保留**：不截断、不补省略号。
///
/// 曾经这里断言「超长按字符截断到 120 + 补 `…`」，现按定稿口径删除代码截断
/// （长文本稀释检索信号的理由已不成立，且半句加省略号对语音播报更差）。
/// 删掉截断后必须留这条正向覆盖：否则「不截断」这个新行为没有任何测试兜底，
/// 下次有人顺手加回 `take(120)` 也不会红。
#[test]
fn take_call_intent_preserves_long_text_verbatim() {
    // 远越过已删除的字符上限（原为三位数常量）；用中英混排确保不是按字节切
    let long = format!("{}then read the doc", "长".repeat(400));
    let mut args = serde_json::json!({CALL_INTENT_KEY: long.clone()});

    let out = take_call_intent(&mut args).expect("长附注是合法输入，不得返回 None");
    assert_eq!(out, long, "长附注必须逐字原样保留");
    assert_eq!(out.chars().count(), long.chars().count(), "字符数不得变化");
    assert!(
        !out.contains('…'),
        "不得补省略号——它会被语音口播念出来，也会让前端误以为内容被裁剪"
    );
    // 两条入口（写记录 / 轨迹展示）走同一个 normalize，行为必须一致
    assert_eq!(
        read_call_intent(&serde_json::json!({CALL_INTENT_KEY: long})).as_deref(),
        Some(long.as_str())
    );
}

/// 空白 / 非字符串 / 缺失一律 `None`，且两个入口一致。
///
/// 附注是锦上添花：任何异常形态都不能影响调用本身，也不能在轨迹里渲染出空串。
#[test]
fn call_intent_rejects_blank_and_non_string_on_both_entries() {
    let bad_values = [
        serde_json::json!("   "),        // 纯空白
        serde_json::json!("\n\t "),      // 空白字符
        serde_json::json!({"why": "x"}), // 模型偶发写成对象
        serde_json::json!(["x"]),        // 或数组
        serde_json::json!(42),           // 或数字
        serde_json::json!(null),         // 或 null
    ];
    for value in bad_values {
        let args = serde_json::json!({CALL_INTENT_KEY: value.clone()});
        assert_eq!(
            read_call_intent(&args),
            None,
            "读取侧必须拒绝非字符串/空白: {value}"
        );
        let mut mut_args = args.clone();
        assert_eq!(
            take_call_intent(&mut mut_args),
            None,
            "取出侧必须拒绝非字符串/空白: {value}"
        );
    }

    // 缺失：两个入口都返回 None
    let absent = serde_json::json!({"path": "work/a.md"});
    assert_eq!(read_call_intent(&absent), None);
    let mut absent_mut = absent.clone();
    assert_eq!(take_call_intent(&mut absent_mut), None);
}

#[test]
fn create_tool_schema_for_llm_marks_parameters_schema_as_object() {
    let schema = schema_for_llm::<crate::api::tool::CreateToolRequest>();
    let params = schema
        .get("properties")
        .and_then(|props| props.get("parameters_schema"))
        .expect("create_tool 必须向模型暴露 parameters_schema 字段");
    let kinds = params.get("type").and_then(|t| t.as_array()).cloned();
    let allowed = kinds.unwrap_or_else(|| {
        params
            .get("type")
            .and_then(|t| t.as_str())
            .map(|s| vec![serde_json::json!(s)])
            .unwrap_or_default()
    });
    assert!(
        allowed.iter().any(|k| k == "object") && !allowed.iter().any(|k| k == "string"),
        "模型看到的 type 必须含 object 且禁止 string（可空来自 Option）；\
         否则会把整个 schema 传成转义 JSON 字符串，\
         被 create_tool 的 validate_tool_parameters_schema 拒绝: {params}"
    );
}

#[test]
fn create_tool_schema_for_llm_marks_config_as_object() {
    let schema = schema_for_llm::<crate::api::tool::CreateToolRequest>();
    let config = schema
        .get("properties")
        .and_then(|props| props.get("config"))
        .expect("create_tool 必须向模型暴露 config 字段");
    let kinds = config.get("type").and_then(|t| t.as_array()).cloned();
    let allowed = kinds.unwrap_or_else(|| {
        config
            .get("type")
            .and_then(|t| t.as_str())
            .map(|s| vec![serde_json::json!(s)])
            .unwrap_or_default()
    });
    assert!(
        allowed.iter().any(|k| k == "object") && !allowed.iter().any(|k| k == "string"),
        "模型看到的 config.type 必须含 object 且禁止 string（可空来自 Option）；\
         否则会把整个配置传成转义 JSON 字符串，\
         直到 shell_tool 反序列化才报 invalid type: string: {config}"
    );
}
