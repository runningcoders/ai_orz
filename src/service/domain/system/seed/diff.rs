//! Diff 算法 + 敏感字段解析（纯函数）
//!
//! 这些函数只接收数据返回结果，不调用任何 DAL 或 domain。
//! 跨 domain 的 DB 读取由 handler 完成，handler 把当前 DB 值作为参数传入。

use super::defs::*;
use common::ontology::PresetOntologyLexicon;
use std::collections::{HashMap, HashSet};

/// 对比两个快照（纯函数）
pub fn diff_snapshots(base: &SeedSnapshot, target: &SeedSnapshot) -> SeedDiff {
    let mut summary = DiffSummary::default();
    let org_diff = diff_organization(&base.organization, &target.organization, &mut summary);

    let users = diff_vec(&base.users, &target.users, &mut summary, |u| u.id.clone());
    let model_providers = diff_vec(
        &base.model_providers,
        &target.model_providers,
        &mut summary,
        |p| p.id.clone(),
    );
    let agents = diff_vec(&base.agents, &target.agents, &mut summary, |a| a.id.clone());
    let skills = diff_vec(&base.skills, &target.skills, &mut summary, |s| s.id.clone());
    let ontology = diff_ontology(&base.ontology, &target.ontology, &mut summary);
    // 新增段位：策略名是 `Ref(name)` 的引用键；工具/绑定/渠道按 ID（绑定按 agent×tool 复合键）
    let policy_definitions = diff_vec(
        &base.policy.definitions,
        &target.policy.definitions,
        &mut summary,
        |d| d.name.clone(),
    );
    let policy_fragments = diff_vec(
        &base.policy.fragments,
        &target.policy.fragments,
        &mut summary,
        |f| f.name.clone(),
    );
    let policy_sets = diff_vec(&base.policy.sets, &target.policy.sets, &mut summary, |s| {
        s.name.clone()
    });
    let mcp_servers = diff_vec(&base.mcp_servers, &target.mcp_servers, &mut summary, |m| {
        m.id.clone()
    });
    let tools = diff_vec(&base.tools, &target.tools, &mut summary, |t| t.id.clone());
    let agent_tools = diff_vec(&base.agent_tools, &target.agent_tools, &mut summary, |b| {
        format!("{}:{}", b.agent_id, b.tool_id)
    });
    let message_channels = diff_vec(
        &base.message_channels,
        &target.message_channels,
        &mut summary,
        |c| c.id.clone(),
    );

    SeedDiff {
        meta: DiffMeta {
            kind: DiffKind::FileVsFile,
            base_source: base.source_organization_id.clone(),
            target_source: target.source_organization_id.clone(),
            compared_at: common::constants::utils::current_timestamp_ms(),
        },
        summary,
        organization: org_diff,
        users,
        model_providers,
        agents,
        skills,
        ontology,
        policy_definitions,
        policy_fragments,
        policy_sets,
        mcp_servers,
        tools,
        agent_tools,
        message_channels,
    }
}

/// 本体词表 diff（纯函数）
///
/// 词表条目无独立 ID（term_key / raw_term 是语义锚点），整体作为单一实体比对：
/// 字段级变更以 JSON 路径呈现在 changes 里。两侧词表均为空返回 `None`
/// （老快照无词表段且目标也无 → 不产生条目、不计数）。
fn diff_ontology(
    base: &PresetOntologyLexicon,
    target: &PresetOntologyLexicon,
    summary: &mut DiffSummary,
) -> Option<DiffEntry<PresetOntologyLexicon>> {
    if base.is_empty() && target.is_empty() {
        return None;
    }
    let id = "ontology".to_string();
    let changes = collect_changes(base, target);
    if changes.is_empty() {
        summary.same_count += 1;
        Some(DiffEntry::Same {
            id,
            current: base.clone(),
        })
    } else if base.is_empty() {
        summary.new_count += 1;
        Some(DiffEntry::New {
            id,
            snapshot: target.clone(),
        })
    } else if target.is_empty() {
        summary.removed_count += 1;
        Some(DiffEntry::Removed {
            id,
            current: base.clone(),
        })
    } else {
        summary.updated_count += 1;
        Some(DiffEntry::Updated {
            id,
            current: base.clone(),
            snapshot: target.clone(),
            changes,
        })
    }
}

fn diff_organization(
    base: &OrganizationDef,
    target: &OrganizationDef,
    summary: &mut DiffSummary,
) -> Option<DiffEntry<OrganizationDef>> {
    let changes = collect_changes(base, target);
    if changes.is_empty() {
        summary.same_count += 1;
        Some(DiffEntry::Same {
            id: base.id.clone(),
            current: base.clone(),
        })
    } else {
        summary.updated_count += 1;
        Some(DiffEntry::Updated {
            id: base.id.clone(),
            current: base.clone(),
            snapshot: target.clone(),
            changes,
        })
    }
}

fn diff_vec<T, F>(
    base: &[T],
    target: &[T],
    summary: &mut DiffSummary,
    id_fn: F,
) -> Vec<DiffEntry<T>>
where
    T: Clone + serde::Serialize,
    F: Fn(&T) -> String,
{
    let mut result = Vec::new();
    let mut base_ids = std::collections::HashSet::new();

    for b in base {
        let id = id_fn(b);
        base_ids.insert(id.clone());
        if let Some(t) = target.iter().find(|t| id_fn(t) == id) {
            let changes = collect_changes(b, t);
            if changes.is_empty() {
                summary.same_count += 1;
                result.push(DiffEntry::Same {
                    id,
                    current: b.clone(),
                });
            } else {
                summary.updated_count += 1;
                result.push(DiffEntry::Updated {
                    id,
                    current: b.clone(),
                    snapshot: t.clone(),
                    changes,
                });
            }
        } else {
            summary.removed_count += 1;
            result.push(DiffEntry::Removed {
                id,
                current: b.clone(),
            });
        }
    }

    for t in target {
        let id = id_fn(t);
        if !base_ids.contains(&id) {
            summary.new_count += 1;
            result.push(DiffEntry::New {
                id,
                snapshot: t.clone(),
            });
        }
    }

    result
}

fn collect_changes<T: serde::Serialize>(base: &T, target: &T) -> Vec<FieldChange> {
    let base_val = serde_json::to_value(base).unwrap_or(serde_json::Value::Null);
    let target_val = serde_json::to_value(target).unwrap_or(serde_json::Value::Null);
    collect_field_changes_recursive(&base_val, &target_val, "")
}

fn collect_field_changes_recursive(
    base: &serde_json::Value,
    target: &serde_json::Value,
    prefix: &str,
) -> Vec<FieldChange> {
    let mut changes = Vec::new();

    match (base, target) {
        (serde_json::Value::Object(base_map), serde_json::Value::Object(target_map)) => {
            for (key, base_val) in base_map {
                let field = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{}.{}", prefix, key)
                };
                if let Some(target_val) = target_map.get(key)
                    && base_val != target_val
                {
                    if base_val.is_object() && target_val.is_object() {
                        changes.extend(collect_field_changes_recursive(
                            base_val, target_val, &field,
                        ));
                    } else {
                        changes.push(FieldChange {
                            field,
                            old_value: base_val.clone(),
                            new_value: target_val.clone(),
                        });
                    }
                }
            }
        }
        _ => {
            if base != target {
                changes.push(FieldChange {
                    field: prefix.to_string(),
                    old_value: base.clone(),
                    new_value: target.clone(),
                });
            }
        }
    }

    changes
}

/// 校验敏感字段是否齐备（纯函数）
///
/// 返回 Err(message) 表示缺少字段；返回 Ok(()) 表示齐备。
///
/// 已在目标环境中存在的实体（ID 命中 `existing_*_ids`）可以留空：写入时会沿用其当前
/// 凭据（见 `resolve_password` / `resolve_api_key`），不强制操作者重新输入已存在的密码
/// 或 API Key。只有**新建**实体才必须补值。
pub fn validate_sensitive_fields(
    snapshot: &SeedSnapshot,
    sensitive_values: &HashMap<String, String>,
    existing_user_ids: &HashSet<String>,
    existing_provider_ids: &HashSet<String>,
) -> Result<(), String> {
    for u in &snapshot.users {
        if u.password_ref == PENDING_INPUT && !existing_user_ids.contains(&u.id) {
            let key = format!("user:{}:password", u.id);
            if !sensitive_values.contains_key(&key) {
                return Err(format!(
                    "缺少敏感字段: {} (新建用户 {} 的密码)",
                    key, u.username
                ));
            }
        }
    }
    for p in &snapshot.model_providers {
        if p.api_key_ref == PENDING_INPUT && !existing_provider_ids.contains(&p.id) {
            let key = format!("model_provider:{}:api_key", p.id);
            if !sensitive_values.contains_key(&key) {
                return Err(format!(
                    "缺少敏感字段: {} (新建 Provider {} 的 API Key)",
                    key, p.name
                ));
            }
        }
    }
    Ok(())
}

/// 校验 **Agent / Decision** 模型都带 `max_context_length`（纯函数）
///
/// 该字段是上下文压缩触发阈值的唯一来源：缺失会让 Provider 落库成 `threshold=0`，
/// `ContextOverflowPolicy` 恒不命中 → Agent 永不压缩上下文，等效于模型信息不完整。
/// 因此导入时与敏感字段同级 fail-fast，而不是静默落库一个残缺配置。
///
/// 豁免：**Embedding**（同样有 token 输入上限，但属**可选**配置——存量快照没有
/// 该字段，强制必填会把已跑通的向量模型判成残缺）与语音五官 **Asr / Tts**
/// （上限分别是音频时长与合成字符数，都不是 token 上下文）。
///
/// ⚠️ 判据统一走 `ModelCapability::requires_context_window()` 这唯一事实源，
/// 不写 `!is_embedding()`：后者是两态推论，会把新能力静默当成「对话类」强制
/// 要求上下文窗口，且编译不报错。与 handler 侧 `create_model_provider` /
/// `update_model_provider` **同源同口径**，否则会出现「能创建但导不进去」。
pub fn validate_provider_context_length(snapshot: &SeedSnapshot) -> Result<(), String> {
    for p in &snapshot.model_providers {
        let capability = common::enums::ModelCapability::from_i32(p.capability);
        if !capability.requires_context_window() {
            continue;
        }
        let has_threshold = crate::models::model_provider::parse_config(&p.config)
            .ok()
            .and_then(|c| c.max_context_length)
            .is_some_and(|v| v > 0);
        if !has_threshold {
            return Err(format!(
                "Agent / Decision 模型「{}」缺少 max_context_length：上下文压缩阈值无法计算，\
                 请在快照中补全后重新导入",
                p.name
            ));
        }
    }
    Ok(())
}

/// 解析密码占位符（纯函数）
///
/// current_password_hash：由 handler 查 DB 传入（None 表示 DB 中无此用户）。
/// `PENDING_INPUT` 优先取调用方补填的明文；未补填但用户已存在时回退为当前密码哈希
/// （导入不应强制重置已存在账号的密码）。`ensure_hashed` 会识别已是 bcrypt 的值并透传。
pub fn resolve_password(
    ref_value: &str,
    user_id: &str,
    sensitive_values: &HashMap<String, String>,
    current_password_hash: Option<&str>,
) -> Result<String, String> {
    match ref_value {
        PENDING_INPUT => {
            let key = format!("user:{}:password", user_id);
            match sensitive_values.get(&key) {
                // 空串视为未填（前端输入后删空会留下空串）：已存在用户沿用现有密码哈希，
                // 避免一次导入把已有账号密码覆盖成空密码；新建且无现值时保留空串交上层处理
                Some(v) if !v.trim().is_empty() => Ok(v.clone()),
                Some(v) => Ok(current_password_hash
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| v.clone())),
                None => current_password_hash
                    .map(str::to_string)
                    .ok_or_else(|| format!("缺少密码: {} (目标环境无此用户，必须提供)", key)),
            }
        }
        INHERIT_CURRENT => current_password_hash
            .map(|s| s.to_string())
            .ok_or_else(|| format!("INHERIT_CURRENT 但 DB 中无用户 {} 的当前密码", user_id)),
        RANDOM_GENERATE => {
            // 生成随机密码（实际场景应由 handler 转换为 hash 并展示明文给管理员）
            Ok(format!("random_{}", uuid::Uuid::now_v7()))
        }
        _ => Err(format!("未知占位符: {}", ref_value)),
    }
}

/// 解析 API Key 占位符（纯函数）
///
/// `PENDING_INPUT` 优先取调用方补填值；未补填但 Provider 已存在时回退为当前 API Key，
/// 避免导入同一组织快照时被迫重输所有 Provider 凭据。
pub fn resolve_api_key(
    ref_value: &str,
    provider_id: &str,
    sensitive_values: &HashMap<String, String>,
    current_api_key: Option<&str>,
) -> Result<String, String> {
    match ref_value {
        PENDING_INPUT => {
            let key = format!("model_provider:{}:api_key", provider_id);
            match sensitive_values.get(&key) {
                // 空串视为未填：已存在 Provider 沿用现有 API Key，避免被空值覆盖；
                // 新建且无现值时保留空串（如模板占位 Provider 的空 key 场景）
                Some(v) if !v.trim().is_empty() => Ok(v.clone()),
                Some(v) => Ok(current_api_key
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| v.clone())),
                None => current_api_key.map(str::to_string).ok_or_else(|| {
                    format!("缺少 API Key: {} (目标环境无此 Provider，必须提供)", key)
                }),
            }
        }
        INHERIT_CURRENT => current_api_key.map(|s| s.to_string()).ok_or_else(|| {
            format!(
                "INHERIT_CURRENT 但 DB 中无 Provider {} 的当前 API Key",
                provider_id
            )
        }),
        _ => Err(format!("未知占位符: {}", ref_value)),
    }
}

/// 解析消息渠道密钥占位符（纯函数）
///
/// 渠道密钥（webhook token / secret / slack bot token）与用户密码、模型 API Key
/// 不同：它只是「出站可选增强」，缺了不该阻断整份快照导入（否则迁移一个带 N 个
/// 渠道的环境要先集齐 N 个令牌）。因此取值顺序为：
/// 调用方补填 → 目标环境已有渠道的现值 → 缺失（None，导入后到渠道页补填）。
///
/// - `ref_value` 为空串：源环境本就没有该密钥 → `None`
/// - `PENDING_INPUT`：已脱敏，按上述顺序解析
/// - 其他字面值：原样使用（兼容在快照里直接改写密钥的场景）
pub fn resolve_channel_secret(
    ref_value: &str,
    channel_id: &str,
    field: &str,
    sensitive_values: &HashMap<String, String>,
    current: Option<&str>,
) -> Option<String> {
    match ref_value {
        "" => None,
        PENDING_INPUT => sensitive_values
            .get(&format!("message_channel:{}:{}", channel_id, field))
            .filter(|v| !v.trim().is_empty())
            .cloned()
            .or_else(|| current.filter(|v| !v.is_empty()).map(str::to_string)),
        literal => Some(literal.to_string()),
    }
}
