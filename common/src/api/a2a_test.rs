//! A2A v1.0 协议实体测试

use super::a2a::*;
use serde_json::json;

#[test]
fn agent_card_serializes_v1_shape() {
    let card = AgentCard {
        name: "Test Org".to_string(),
        description: "test".to_string(),
        version: "1.0.0".to_string(),
        supported_interfaces: vec![AgentInterface {
            url: "http://localhost/a2a".to_string(),
            protocol_binding: "JSONRPC".to_string(),
            protocol_version: PROTOCOL_VERSION.to_string(),
            tenant: None,
        }],
        capabilities: AgentCapabilities {
            streaming: true,
            push_notifications: false,
            extended_agent_card: None,
            extensions: vec![],
        },
        skills: vec![AgentSkill {
            id: "chat".to_string(),
            name: "对话".to_string(),
            description: None,
            tags: vec![],
            examples: None,
        }],
        default_input_modes: vec!["text/plain".to_string()],
        default_output_modes: vec!["text/plain".to_string()],
        provider: None,
        documentation_url: None,
        icon_url: None,
        security_schemes: None,
        security_requirements: None,
        signatures: None,
    };

    let json = serde_json::to_value(&card).unwrap();
    assert_eq!(json["name"], "Test Org");
    assert_eq!(json["description"], "test");
    assert_eq!(json["version"], "1.0.0");
    assert_eq!(json["supportedInterfaces"][0]["protocolBinding"], "JSONRPC");
    assert_eq!(json["supportedInterfaces"][0]["protocolVersion"], "1.0");
    assert_eq!(json["capabilities"]["streaming"], true);
    assert_eq!(json["skills"][0]["id"], "chat");
    assert!(json.get("url").is_none(), "v1.0 卡片不再有根级 url");
}

#[test]
fn jsonrpc_response_success_serializes_correctly() {
    let resp = JsonRpcResponse::success(json!(1), json!({"id": "task-1"}));
    let json_val = serde_json::to_value(&resp).unwrap();
    assert_eq!(json_val["jsonrpc"], "2.0");
    assert_eq!(json_val["id"], 1);
    assert_eq!(json_val["result"]["id"], "task-1");
    assert!(json_val.get("error").is_none());
}

#[test]
fn jsonrpc_response_error_serializes_correctly() {
    let resp = JsonRpcResponse::error(
        json!(1),
        error_codes::TASK_NOT_FOUND,
        "Task not found".to_string(),
    );
    let json_val = serde_json::to_value(&resp).unwrap();
    assert_eq!(json_val["jsonrpc"], "2.0");
    assert_eq!(json_val["error"]["code"], error_codes::TASK_NOT_FOUND);
    assert_eq!(json_val["error"]["message"], "Task not found");
}

#[test]
fn part_has_no_kind_discriminator() {
    let part = A2aPart::text("hello");
    let json_val = serde_json::to_value(&part).unwrap();
    assert_eq!(json_val["text"], "hello");
    assert!(json_val.get("kind").is_none());
    assert!(json_val.get("type").is_none());
}

#[test]
fn a2a_task_state_serializes_screaming_snake_case() {
    let state = A2aTaskState::InputRequired;
    assert_eq!(
        serde_json::to_value(state).unwrap(),
        "TASK_STATE_INPUT_REQUIRED"
    );
    assert_eq!(
        serde_json::to_value(A2aTaskState::Completed).unwrap(),
        "TASK_STATE_COMPLETED"
    );
    assert!(A2aTaskState::Completed.is_terminal());
    assert!(!A2aTaskState::Working.is_terminal());
}

#[test]
fn send_message_params_deserializes_v1_shape() {
    let json_str = r#"{
        "message": {
            "messageId": "msg-1",
            "role": "ROLE_USER",
            "parts": [{"text": "你好"}]
        }
    }"#;
    let params: A2aSendMessageParams = serde_json::from_str(json_str).unwrap();
    assert_eq!(params.message.message_id, "msg-1");
    assert_eq!(params.message.role, A2aMessageRole::User);
    assert_eq!(params.message.parts.len(), 1);
    assert_eq!(params.message.parts[0].as_text(), Some("你好"));
    assert!(params.configuration.is_none());
}

#[test]
fn stream_response_uses_member_discrimination() {
    let resp = StreamResponse {
        task: None,
        message: None,
        status_update: Some(TaskStatusUpdateEvent {
            task_id: "t-1".to_string(),
            context_id: "c-1".to_string(),
            status: A2aTaskStatus {
                state: A2aTaskState::Completed,
                message: None,
                timestamp: None,
            },
            metadata: None,
        }),
        artifact_update: None,
    };
    let json_val = serde_json::to_value(&resp).unwrap();
    assert_eq!(
        json_val["statusUpdate"]["status"]["state"],
        "TASK_STATE_COMPLETED"
    );
    assert!(json_val.get("kind").is_none());
}

#[test]
fn send_message_response_uses_task_or_message_wrapper() {
    let resp = A2aSendMessageResponse {
        task: Some(A2aTask {
            id: "t-1".to_string(),
            context_id: Some("c-1".to_string()),
            status: A2aTaskStatus {
                state: A2aTaskState::Working,
                message: None,
                timestamp: None,
            },
            artifacts: vec![],
            history: vec![],
            metadata: None,
        }),
        message: None,
    };
    let json_val = serde_json::to_value(&resp).unwrap();
    assert_eq!(json_val["task"]["id"], "t-1");
    assert_eq!(json_val["task"]["contextId"], "c-1");
    assert!(json_val.get("message").is_none());
    assert!(json_val.get("id").is_none(), "result 不得是裸 Task");
}

#[test]
fn error_codes_match_v1_spec() {
    assert_eq!(error_codes::TASK_NOT_FOUND, -32001);
    assert_eq!(error_codes::TASK_NOT_CANCELABLE, -32002);
    assert_eq!(error_codes::PUSH_NOTIFICATION_NOT_SUPPORTED, -32003);
    assert_eq!(error_codes::UNSUPPORTED_OPERATION, -32004);
    assert_eq!(error_codes::CONTENT_TYPE_NOT_SUPPORTED, -32005);
    assert_eq!(error_codes::INVALID_AGENT_RESPONSE, -32006);
    assert_eq!(error_codes::EXTENDED_AGENT_CARD_NOT_CONFIGURED, -32007);
    assert_eq!(error_codes::EXTENSION_SUPPORT_REQUIRED, -32008);
    assert_eq!(error_codes::VERSION_NOT_SUPPORTED, -32009);
}
