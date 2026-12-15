//! Tool Provider 配置管理测试
//!
//! 工具提供商配置的 CRUD 测试，属于财务领域

#[cfg(test)]
mod tests {
    use crate::models::tool::{Tool, ToolPo};
    use crate::pkg::RequestContext;
    use crate::service::domain::finance;
    use common::enums::{ControlMode, ToolProtocol};
    use serde_json::{Value, json};
    use sqlx::SqlitePool;

    fn valid_http_config() -> Value {
        json!({
            "actions": [{
                "action": "search",
                "description": "关键词搜索",
                "method": "GET",
                "url": "https://api.example.com/search"
            }],
            "timeout_ms": 1000,
            "response_max_bytes": 1024
        })
    }

    fn http_management_tool(name: &str) -> Tool {
        let po = ToolPo::new(
            String::new(),
            name.to_string(),
            "Domain HTTP tool".to_string(),
            ToolProtocol::Http,
            valid_http_config(),
            None,
            vec![],
            Some("test-user".to_string()),
        );
        Tool::from_po_for_management(po)
    }

    fn mcp_management_tool(name: &str) -> Tool {
        let po = ToolPo::new(
            String::new(),
            name.to_string(),
            "Domain MCP tool".to_string(),
            ToolProtocol::Mcp,
            json!({
                "server_id": "echo-server",
                "actions": [{
                    "name": "echo",
                    "description": "回显",
                    "parameters_schema": {"type": "object", "properties": {}}
                }]
            }),
            Some(json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            })),
            vec!["mcp".to_string()],
            Some("test-user".to_string()),
        );
        Tool::from_po_for_management(po)
    }

    async fn init_test_env(
        pool: SqlitePool,
    ) -> (std::sync::Arc<dyn finance::FinanceDomain>, RequestContext) {
        // 统一业务层初始化（config + ToolCallLogger + dao/dal/domain init_all）
        crate::pkg::request_context_test_support::init_service_for_test();

        // 创建 Domain
        let domain = finance::new(
            crate::service::dal::model_provider::dal(),
            crate::service::dal::message_channel::dal(),
            crate::service::dal::mcp_server::dal(),
            crate::service::dal::mcp_tool::dal(),
            crate::service::dal::tool::dal(),
            crate::service::dal::brain::dal(),
            crate::service::dal::attachment::dal(),
        );

        let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

        (domain, ctx)
    }

    #[sqlx::test]
    async fn test_list_tools(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;

        let result = domain.tool_provider_manage().list_tools(ctx).await;
        assert!(result.is_ok(), "list_tools should succeed");
    }

    #[sqlx::test]
    async fn test_get_tool_not_found(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;

        let result = domain
            .tool_provider_manage()
            .get_tool(ctx, "non-existent-id")
            .await;
        assert!(result.is_ok(), "get_tool should succeed even if not found");
        assert!(
            result.unwrap().is_none(),
            "should return None for non-existent tool"
        );
    }

    #[sqlx::test]
    async fn test_delete_tool(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;

        let tool = http_management_tool("domain-delete-http-tool");
        let tool_id = tool.po.id.clone();
        domain
            .tool_provider_manage()
            .create_tool(ctx.clone(), &tool)
            .await
            .unwrap();

        let stored = domain
            .tool_provider_manage()
            .get_tool(ctx.clone(), &tool_id)
            .await
            .unwrap()
            .expect("created tool should be readable for management");

        let result = domain
            .tool_provider_manage()
            .delete_tool(ctx.clone(), &stored)
            .await;
        assert!(result.is_ok(), "delete_tool should succeed: {:?}", result);

        let got = domain
            .tool_provider_manage()
            .get_tool(ctx.clone(), &tool_id)
            .await
            .unwrap();
        assert!(got.is_none(), "deleted tool should not be found");
    }

    #[sqlx::test]
    async fn test_create_http_tool_accepts_auto_control_mode(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let mut tool = http_management_tool("domain-http-auto-accepted");
        tool.po.control_mode = ControlMode::Auto;

        let result = domain
            .tool_provider_manage()
            .create_tool(ctx.clone(), &tool)
            .await;

        assert!(result.is_ok(), "HTTP tools should accept Auto control mode");
    }

    #[sqlx::test]
    async fn test_update_http_tool_accepts_auto_control_mode(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let tool = http_management_tool("domain-http-update-auto-accepted");
        let tool_id = tool.po.id.clone();
        domain
            .tool_provider_manage()
            .create_tool(ctx.clone(), &tool)
            .await
            .unwrap();

        let mut stored = domain
            .tool_provider_manage()
            .get_tool(ctx.clone(), &tool_id)
            .await
            .unwrap()
            .expect("created tool should be readable for management");
        stored.po.control_mode = ControlMode::Auto;

        let result = domain
            .tool_provider_manage()
            .update_tool(ctx.clone(), &stored)
            .await;

        assert!(
            result.is_ok(),
            "HTTP tools should accept Auto control mode on update"
        );
    }

    #[sqlx::test]
    async fn test_create_http_tool_rejects_invalid_config_before_persist(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let mut tool = http_management_tool("domain-http-invalid-config");
        tool.po.config = json!({
            "method": "PUT",
            "url": "https://api.example.com/search"
        });
        let tool_id = tool.po.id.clone();

        let result = domain
            .tool_provider_manage()
            .create_tool(ctx.clone(), &tool)
            .await;

        assert!(result.is_err(), "invalid HTTP config should be rejected");
        let stored = domain
            .tool_provider_manage()
            .get_tool(ctx.clone(), &tool_id)
            .await
            .unwrap();
        assert!(stored.is_none(), "invalid HTTP tool must not be persisted");
    }

    #[sqlx::test]
    async fn test_create_mcp_tool_rejects_auto_control_mode(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let mut tool = mcp_management_tool("domain-mcp-auto-rejected");
        tool.po.control_mode = ControlMode::Auto;
        let tool_id = tool.po.id.clone();

        let result = domain
            .tool_provider_manage()
            .create_tool(ctx.clone(), &tool)
            .await;

        assert!(result.is_err(), "MCP tools should be manual-only");
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Mcp/Shell Tool"));
        assert!(error.contains("Manual"));

        let stored = domain
            .tool_provider_manage()
            .get_tool(ctx.clone(), &tool_id)
            .await
            .unwrap();
        assert!(stored.is_none(), "Auto MCP tool must not be persisted");
    }

    #[sqlx::test]
    async fn test_update_mcp_tool_rejects_auto_control_mode(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let tool = mcp_management_tool("domain-mcp-update-auto-rejected");
        let tool_id = tool.po.id.clone();
        domain
            .tool_provider_manage()
            .create_tool(ctx.clone(), &tool)
            .await
            .unwrap();

        let mut stored = domain
            .tool_provider_manage()
            .get_tool(ctx.clone(), &tool_id)
            .await
            .unwrap()
            .expect("created MCP tool should be readable for management");
        stored.po.control_mode = ControlMode::Auto;

        let result = domain
            .tool_provider_manage()
            .update_tool(ctx.clone(), &stored)
            .await;

        assert!(result.is_err(), "MCP tools should reject Auto on update");
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Mcp/Shell Tool"));
        assert!(error.contains("Manual"));
    }

    fn tagged_http_tool(name: &str, tags: Vec<String>) -> Tool {
        let po = ToolPo::new(
            String::new(),
            name.to_string(),
            "tagged tool".to_string(),
            ToolProtocol::Http,
            valid_http_config(),
            None,
            tags,
            Some("test-user".to_string()),
        );
        Tool::from_po_for_management(po)
    }

    fn agent_caller(base: &RequestContext, agent_id: &str) -> RequestContext {
        base.to_builder()
            .caller_type(common::enums::CallerType::Agent)
            .agent_id(agent_id)
            .build()
    }

    async fn insert_tool(
        domain: &std::sync::Arc<dyn finance::FinanceDomain>,
        ctx: &RequestContext,
        tool: &Tool,
    ) -> String {
        let id = tool.po.id.clone();
        domain
            .tool_provider_manage()
            .create_tool(ctx.clone(), tool)
            .await
            .expect("insert tool");
        id
    }

    /// ⚠️ 受限工具包的**第二条**封堵：`install_tool_pack` 只拦按 tag 整包装，
    /// 单工具显式绑定是独立入口。少了这条，Agent 可把 admin 工具绑给自己提权。
    #[sqlx::test]
    async fn agent_cannot_bind_restricted_tool_by_id(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let tool_id = insert_tool(
            &domain,
            &ctx,
            &tagged_http_tool("admin-tool", vec!["admin".to_string()]),
        )
        .await;

        let err = domain
            .tool_provider_manage()
            .bind_tool_to_agent(agent_caller(&ctx, "agent-self"), "agent-self", &tool_id)
            .await
            .expect_err("Agent 不得自行绑定受限工具");
        assert!(err.to_string().contains("受限工具"), "{err}");
    }

    /// 归一化变体也要挡住（与 `install_tool_pack` 的护栏同口径）。
    #[sqlx::test]
    async fn restricted_tag_variants_are_rejected(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let tool_id = insert_tool(
            &domain,
            &ctx,
            &tagged_http_tool("admin-variant-tool", vec![" ADMIN ".to_string()]),
        )
        .await;

        let err = domain
            .tool_provider_manage()
            .bind_tool_to_agent(agent_caller(&ctx, "agent-self"), "agent-self", &tool_id)
            .await
            .expect_err("大小写 / 空白变体同样必须拒绝");
        assert!(err.to_string().contains("受限工具"), "{err}");
    }

    /// 管理员经 HTTP 显式授权仍放行：`publish_skill` 收口人等预设场景依赖它。
    #[sqlx::test]
    async fn user_can_bind_restricted_tool_by_id(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let tool_id = insert_tool(
            &domain,
            &ctx,
            &tagged_http_tool("admin-user-tool", vec!["admin".to_string()]),
        )
        .await;

        domain
            .tool_provider_manage()
            .bind_tool_to_agent(ctx, "agent-target", &tool_id)
            .await
            .expect("管理员 User 显式授权必须放行");
    }

    #[sqlx::test]
    async fn agent_can_bind_ordinary_tool_to_itself(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let tool_id = insert_tool(
            &domain,
            &ctx,
            &tagged_http_tool("ordinary-tool", vec!["project_management".to_string()]),
        )
        .await;

        domain
            .tool_provider_manage()
            .bind_tool_to_agent(agent_caller(&ctx, "agent-self"), "agent-self", &tool_id)
            .await
            .expect("非受限工具绑给自己不受影响");
    }

    /// 归属校验必须用「改写前」的 ctx：domain 内会把 agent_id 改成目标，
    /// 改写后再判会恒真、封堵形同虚设。
    #[sqlx::test]
    async fn agent_cannot_bind_tool_to_another_agent(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let tool_id = insert_tool(
            &domain,
            &ctx,
            &tagged_http_tool(
                "ordinary-other-tool",
                vec!["project_management".to_string()],
            ),
        )
        .await;

        let err = domain
            .tool_provider_manage()
            .bind_tool_to_agent(agent_caller(&ctx, "agent-self"), "agent-other", &tool_id)
            .await
            .expect_err("Agent 不得给别的 Agent 授权");
        assert!(err.to_string().contains("只能把工具绑定给自己"), "{err}");
    }

    /// 端到端：走 handler（内置工具直调入口）时归属校验仍有效。
    /// 反事实：handler 若在调 domain 前改写 `agent_id`，domain 会把目标误当
    /// 调用者，本用例必红。
    #[sqlx::test]
    async fn handler_chain_keeps_caller_identity(pool: SqlitePool) {
        let (domain, ctx) = init_test_env(pool).await;
        let tool_id = insert_tool(
            &domain,
            &ctx,
            &tagged_http_tool("handler-chain-tool", vec!["project_management".to_string()]),
        )
        .await;

        let err = crate::handlers::finance::tool::bind_tool_to_agent::bind_tool_to_agent(
            agent_caller(&ctx, "agent-self"),
            common::api::BindToolToAgentRequest {
                agent_id: "agent-other".to_string(),
                tool_id,
            },
        )
        .await
        .expect_err("通过 handler 也不得给别的 Agent 授权");
        assert!(err.to_string().contains("只能把工具绑定给自己"), "{err}");
    }

    /// 静态护栏：钉住「handler 不改写 agent_id」这条接线前提。
    #[test]
    fn bind_handler_does_not_rewrite_agent_id_before_domain() {
        let src = include_str!("../../../handlers/finance/tool/bind_tool_to_agent.rs");
        assert!(
            !src.contains("to_builder().agent_id("),
            "handler 提前改写 agent_id 会让 domain 的归属校验恒真失效"
        );
    }
}
