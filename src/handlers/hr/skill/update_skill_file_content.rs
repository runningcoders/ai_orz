//! Handler: PUT /api/v1/skills/{skill_id}/files/{*filename} - 创建或更新 Skill 文件

use crate::pkg::RequestContext;
use crate::service::domain::hr::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{UpdateSkillFileContentRequest, UpdateSkillFileContentResponse};
use common::error::Result;
/// Create a new file or update the content of an existing text file in a skill. If the file doesn't exist, it will be created. If it exists, it will be overwritten.
///
/// `self_evolution` 是 Reflex 旁路大脑写回（skill.md / reflex.ruleset /
/// reflex.ruleset.json / game.protocol.json）与 Settle 沉淀写技能的最小集。
/// 快判路径（ReflexRoute::Ruleset）不跑思考图、不拿工具集，整文件覆盖只在反思 /
/// 沉淀阶段可达。整文件覆盖自带 `expected_updated_at` 乐观锁；domain 侧对反射技能
/// 的声明文件做规则集存在性 / 协议编译校验，写 `reflex.ruleset.json` 则联动落策略
/// 三表并同步引用（禁改 `builtin.*`，见 hr/skill.rs::apply_reflex_ruleset_source）。
#[register_handler_tool(
    id = "update_skill_file_content",
    name = "Update Skill File",
    description = "Create or fully overwrite a single text file inside a skill, such as its main skill.md. Pass expected_updated_at (the skill's updated_at in seconds) for optimistic locking — a mismatch returns Conflict. Returns an empty confirmation.",
    params = "common::api::UpdateSkillFileContentRequest",
    tags = "skill_management,self_evolution"
)]
#[generate_http_handler]
pub async fn update_skill_file_content(
    ctx: RequestContext,
    params: UpdateSkillFileContentRequest,
) -> Result<UpdateSkillFileContentResponse> {
    domain()
        .skill_manage()
        .update_skill_file_content(
            ctx,
            &params.skill_id,
            &params.filename,
            &params.content,
            params.expected_updated_at,
        )
        .await?;

    // 协议更新的后续动作（重编译反射产物）由技能域发事件、消费者异步跟进，
    // 这里保持纯写入口。
    Ok(UpdateSkillFileContentResponse {})
}
