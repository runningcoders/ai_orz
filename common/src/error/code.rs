//! ErrorCode definition using the define_error_codes! macro.

use super::define_error_codes;

define_error_codes! {
    general {
        InvalidRequest {
            type: Validation,
            http: 400,
            code: "invalid_request",
        }
        Unauthorized {
            type: Auth,
            http: 401,
            code: "unauthorized",
        }
        Forbidden {
            type: Permission,
            http: 403,
            code: "forbidden",
        }
        ResourceNotFound {
            type: Biz,
            http: 404,
            code: "resource_not_found",
        }
        NotFound {
            type: Biz,
            http: 404,
            code: "not_found",
        }
        ResourceConflict {
            type: Biz,
            http: 409,
            code: "resource_conflict",
        }
        Conflict {
            type: Biz,
            http: 409,
            code: "conflict",
        }
        PayloadTooLarge {
            type: Validation,
            http: 413,
            code: "payload_too_large",
        }
        InvalidToken {
            type: Auth,
            http: 401,
            code: "invalid_token",
        }
        DbQueryFailed {
            type: Db,
            http: 500,
            code: "db_query_failed",
        }
        DbMigrationFailed {
            type: Db,
            http: 500,
            code: "db_migration_failed",
        }
        IoError {
            type: Io,
            http: 500,
            code: "io_error",
        }
        ThirdPartyUnavailable {
            type: Third,
            http: 502,
            code: "third_party_unavailable",
        }
        ThirdPartyError {
            type: Third,
            http: 500,
            code: "third_party_error",
        }
        ToolAutoModeNotSupported {
            type: Tool,
            http: 400,
            code: "tool_auto_mode_not_supported",
        }
        ToolParameterInvalid {
            type: Tool,
            http: 400,
            code: "tool_parameter_invalid",
        }
        ToolExecutionFailed {
            type: Tool,
            http: 500,
            code: "tool_execution_failed",
        }
        NetworkError {
            type: Network,
            http: 503,
            code: "network_error",
        }
        RuntimeAwakenFailed {
            type: Runtime,
            http: 500,
            code: "runtime_awaken_failed",
        }
        ConfigMissing {
            type: Config,
            http: 500,
            code: "config_missing",
        }
        ConfigInvalid {
            type: Config,
            http: 500,
            code: "config_invalid",
        }
        UnsupportedOperation {
            type: Biz,
            http: 400,
            code: "unsupported_operation",
        }
        ChannelPushFailed {
            type: Runtime,
            http: 500,
            code: "channel_push_failed",
        }
        JwtInvalid {
            type: Auth,
            http: 401,
            code: "jwt_invalid",
        }
        EmbeddingProviderSwitchRequired {
            type: Biz,
            http: 409,
            code: "embedding_provider_switch_required",
        }
        SourceNodeNotFound {
            type: Biz,
            http: 404,
            code: "source_node_not_found",
        }
        TargetNodeNotFound {
            type: Biz,
            http: 404,
            code: "target_node_not_found",
        }
        PlaceholderNodeIdRejected {
            type: Validation,
            http: 400,
            code: "placeholder_node_id_rejected",
        }
        InvalidNodeId {
            type: Validation,
            http: 400,
            code: "invalid_node_id",
        }
        DuplicateActiveEdge {
            type: Biz,
            http: 409,
            code: "duplicate_active_edge",
        }
        PropertyTypeMismatch {
            type: Validation,
            http: 400,
            code: "property_type_mismatch",
        }
        PropertyNumberOutOfRange {
            type: Validation,
            http: 400,
            code: "property_number_out_of_range",
        }
        PropertyNotInEnumValue {
            type: Validation,
            http: 400,
            code: "property_not_in_enum_value",
        }
        PropertyCardinalityExceeded {
            type: Validation,
            http: 400,
            code: "property_cardinality_exceeded",
        }
        PropertyTargetNotAllowed {
            type: Validation,
            http: 400,
            code: "property_target_not_allowed",
        }
        PropertyUndefined {
            type: Validation,
            http: 400,
            code: "property_undefined",
        }
        PropertyDomainClassNotAllowed {
            type: Validation,
            http: 400,
            code: "property_domain_class_not_allowed",
        }
        Internal {
            type: System,
            http: 500,
            code: "internal",
        }
    }

    model {
        ModelRateLimited {
            type: Model,
            http: 429,
            code: "model_rate_limited",
            message: "模型服务请求过于频繁（触发限流），请稍后重试。",
        }
        ModelServerError {
            type: Model,
            http: 503,
            code: "model_server_error",
            message: "模型服务暂时不可用，请稍后重试。",
        }
        ModelBadRequest {
            type: Model,
            http: 400,
            code: "model_bad_request",
            message: "发送给模型的请求存在问题，请联系管理员。",
        }
        ModelAuth {
            type: Model,
            http: 401,
            code: "model_auth",
            message: "模型服务鉴权失败，请检查 API Key 配置或联系管理员。",
        }
        ModelContentFiltered {
            type: Model,
            http: 400,
            code: "model_content_filtered",
            message: "模型响应被内容安全策略拦截，请调整你的提问后重试。",
        }
    }

    external_cli {
        ExternalCliTimeout {
            type: Third,
            http: 502,
            code: "external_cli_timeout",
        }
        ExternalCliAuthOrQuota {
            type: Third,
            http: 502,
            code: "external_cli_auth_or_quota",
        }
        ExternalCliNoOutput {
            type: Third,
            http: 502,
            code: "external_cli_no_output",
        }
        ExternalCliNonZeroExit {
            type: Third,
            http: 502,
            code: "external_cli_non_zero_exit",
        }
        ExternalCliReportedError {
            type: Third,
            http: 502,
            code: "external_cli_reported_error",
        }
    }
}

pub use generated::ErrorCode;
