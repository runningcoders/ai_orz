//! 策略配置写入前的纯校验与审计兜底。
//!
//! 归属 pkg 而非 domain：规则集的写路径不止一条——system domain 的配置管理、
//! 反射技能 DAL 的联动更新都会写同一批表。若把校验留在 domain，DAL 为了复用
//! 就得反向依赖 domain（禁止）。这里只依赖 `common::error` / `serde_json` /
//! `RequestContext`（均在 pkg 或 common 内），零 DAO、零 DAL、零 domain。
//!
//! ⚠️ 只校验「值本身的形态」，不校验跨记录引用（Ref 是否解析得到、片段是否被
//! 策略集引用）——后者需要 DAO 快照，由调用侧（domain / DAL）自己编排。

use crate::pkg::RequestContext;
use common::constants::utils::current_timestamp_ms;
use common::error::{Result, bail_err, err};
use common::id::TimeId;

/// `name` 是 `Ref(name)` 的寻址键：前后空白 / 超长会让规则树永远解析不到，入口挡住
pub fn validate_name(name: &str, label: &str) -> Result<()> {
    if name.trim().is_empty() || name.chars().count() > 128 || name.trim() != name {
        bail_err!(
            InvalidRequest,
            "{} name 必须是 1~128 字符且无前后空白: '{}'",
            label,
            name
        );
    }
    Ok(())
}

/// 保存入口只接受启用态；`status=0` 必须走 `disable_*`，否则记录会从快照静默消失，
/// 调用方却拿到 Ok，runtime 悄悄回退代码常量而没人知道。
pub fn validate_save_status(status: i32, label: &str) -> Result<()> {
    if status != 1 {
        bail_err!(
            InvalidRequest,
            "{} 保存时 status 必须为 1；停用请使用 disable_*（实际 {}）",
            label,
            status
        );
    }
    Ok(())
}

/// 任意合法 JSON（算子参数 `params_json` 用）
pub fn validate_json(value: &str, label: &str) -> Result<()> {
    serde_json::from_str::<serde_json::Value>(value)
        .map_err(|e| err!(InvalidRequest, "{} 不是合法 JSON: {}", label, e))?;
    Ok(())
}

/// 规则树必须是 JSON 对象（loader 的单键节点格式 / Behavior serde 格式皆然）
pub fn validate_tree_json(tree_json: &str, label: &str) -> Result<()> {
    let value = serde_json::from_str::<serde_json::Value>(tree_json)
        .map_err(|e| err!(InvalidRequest, "{} 规则树不是合法 JSON: {}", label, e))?;
    if !value.is_object() {
        bail_err!(InvalidRequest, "{} 规则树必须是 JSON 对象", label);
    }
    Ok(())
}

/// 算子类型等必填短字段不允许空白
pub fn validate_non_empty(value: &str, label: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail_err!(InvalidRequest, "{} 不能为空", label);
    }
    Ok(())
}

/// 三类 PO 共用的审计兜底：新记录生成 id，创建/更新审计缺失时填当前时间与上下文用户。
///
/// 纯函数：不查旧记录。「按 name 保留旧 id/created_at/created_by」属于跨记录 I/O，
/// 留在调用侧（domain / DAL）做，再把结果交给这里补齐。
pub fn fill_audit(
    id: &mut String,
    created_at: &mut i64,
    created_by: &mut Option<String>,
    updated_at: &mut i64,
    updated_by: &mut Option<String>,
    ctx: &RequestContext,
) {
    if id.trim().is_empty() {
        *id = TimeId::generate().to_string();
    }
    let now = current_timestamp_ms();
    if *created_at == 0 {
        *created_at = now;
    }
    if *updated_at == 0 {
        *updated_at = now;
    }
    if created_by.is_none() || updated_by.is_none() {
        let actor = ctx.user_id.clone().or_else(|| ctx.username.clone());
        if created_by.is_none() {
            *created_by = actor.clone();
        }
        if updated_by.is_none() {
            *updated_by = actor;
        }
    }
}
