//! SQLite implementation of PolicyDefDao.

use std::sync::{Arc, OnceLock};

use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
use crate::pkg::RequestContext;
use crate::service::dao::policy::{PolicyConfigSnapshot, PolicyDefDao};
use async_trait::async_trait;
use common::error::Result;
use sqlx::Row;

static POLICY_DAO: OnceLock<Arc<dyn PolicyDefDao + Send + Sync>> = OnceLock::new();

pub fn new() -> Arc<dyn PolicyDefDao + Send + Sync> {
    Arc::new(PolicyDaoSqliteImpl)
}

pub fn dao() -> Arc<dyn PolicyDefDao + Send + Sync> {
    POLICY_DAO
        .get()
        .cloned()
        .expect("Policy DAO not initialized. Call dao::policy::init() first.")
}

pub fn init() {
    POLICY_DAO.set(new()).ok();
}

#[derive(Clone, Default)]
struct PolicyDaoSqliteImpl;

#[async_trait]
impl PolicyDefDao for PolicyDaoSqliteImpl {
    async fn upsert_definition(&self, ctx: RequestContext, po: &PolicyDefinitionPo) -> Result<()> {
        let pool = ctx.db_pool();
        sqlx::query(
            r#"
            INSERT INTO policy_definitions (
                id, name, kind, params_json, required_facts, domain_tags,
                description, version, status, created_at, updated_at, created_by, updated_by
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(name) DO UPDATE SET
                kind = excluded.kind,
                params_json = excluded.params_json,
                required_facts = excluded.required_facts,
                domain_tags = excluded.domain_tags,
                description = excluded.description,
                version = policy_definitions.version + 1,
                status = excluded.status,
                updated_at = excluded.updated_at,
                updated_by = excluded.updated_by
            "#,
        )
        .bind(&po.id)
        .bind(&po.name)
        .bind(&po.kind)
        .bind(&po.params_json)
        .bind(&po.required_facts)
        .bind(&po.domain_tags)
        .bind(&po.description)
        .bind(po.version)
        .bind(po.status)
        .bind(po.created_at)
        .bind(po.updated_at)
        .bind(&po.created_by)
        .bind(&po.updated_by)
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn get_definition(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<PolicyDefinitionPo>> {
        let pool = ctx.db_pool();
        let row = sqlx::query(
            r#"SELECT * FROM policy_definitions WHERE name = ? AND status = 1 LIMIT 1"#,
        )
        .bind(name)
        .fetch_optional(pool)
        .await?;
        Ok(row.map(|r| PolicyDefinitionPo {
            id: r.get("id"),
            name: r.get("name"),
            kind: r.get("kind"),
            params_json: r.get("params_json"),
            required_facts: r.get("required_facts"),
            domain_tags: r.get("domain_tags"),
            description: r.get("description"),
            version: r.get("version"),
            status: r.get("status"),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
            created_by: r.get("created_by"),
            updated_by: r.get("updated_by"),
        }))
    }

    async fn disable_definition(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool> {
        let rows = sqlx::query(
            r#"UPDATE policy_definitions SET status = 0, updated_at = ?, updated_by = ? WHERE name = ? AND status = 1"#,
        )
        .bind(common::constants::utils::current_timestamp_ms())
        .bind(updated_by)
        .bind(name)
        .execute(ctx.db_pool())
        .await?;
        Ok(rows.rows_affected() > 0)
    }

    async fn upsert_fragment(&self, ctx: RequestContext, po: &RuleFragmentPo) -> Result<()> {
        let pool = ctx.db_pool();
        sqlx::query(
            r#"
            INSERT INTO rule_fragments (
                id, name, kind, tree_json, required_facts, domain_tags,
                description, version, status, created_at, updated_at, created_by, updated_by
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(name) DO UPDATE SET
                kind = excluded.kind,
                tree_json = excluded.tree_json,
                required_facts = excluded.required_facts,
                domain_tags = excluded.domain_tags,
                description = excluded.description,
                version = rule_fragments.version + 1,
                status = excluded.status,
                updated_at = excluded.updated_at,
                updated_by = excluded.updated_by
            "#,
        )
        .bind(&po.id)
        .bind(&po.name)
        .bind(&po.kind)
        .bind(&po.tree_json)
        .bind(&po.required_facts)
        .bind(&po.domain_tags)
        .bind(&po.description)
        .bind(po.version)
        .bind(po.status)
        .bind(po.created_at)
        .bind(po.updated_at)
        .bind(&po.created_by)
        .bind(&po.updated_by)
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn get_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<RuleFragmentPo>> {
        let pool = ctx.db_pool();
        let row =
            sqlx::query(r#"SELECT * FROM rule_fragments WHERE name = ? AND status = 1 LIMIT 1"#)
                .bind(name)
                .fetch_optional(pool)
                .await?;
        Ok(row.map(|r| RuleFragmentPo {
            id: r.get("id"),
            name: r.get("name"),
            kind: r.get("kind"),
            tree_json: r.get("tree_json"),
            required_facts: r.get("required_facts"),
            domain_tags: r.get("domain_tags"),
            description: r.get("description"),
            version: r.get("version"),
            status: r.get("status"),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
            created_by: r.get("created_by"),
            updated_by: r.get("updated_by"),
        }))
    }

    async fn disable_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool> {
        let rows = sqlx::query(
            r#"UPDATE rule_fragments SET status = 0, updated_at = ?, updated_by = ? WHERE name = ? AND status = 1"#,
        )
        .bind(common::constants::utils::current_timestamp_ms())
        .bind(updated_by)
        .bind(name)
        .execute(ctx.db_pool())
        .await?;
        Ok(rows.rows_affected() > 0)
    }

    async fn upsert_set(&self, ctx: RequestContext, po: &PolicySetPo) -> Result<()> {
        let pool = ctx.db_pool();
        sqlx::query(
            r#"
            INSERT INTO policy_sets (
                id, name, kind, tree_json, output_kind, required_facts, domain_tags,
                description, version, status, created_at, updated_at, created_by, updated_by
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(name) DO UPDATE SET
                kind = excluded.kind,
                tree_json = excluded.tree_json,
                output_kind = excluded.output_kind,
                required_facts = excluded.required_facts,
                domain_tags = excluded.domain_tags,
                description = excluded.description,
                version = policy_sets.version + 1,
                status = excluded.status,
                updated_at = excluded.updated_at,
                updated_by = excluded.updated_by
            "#,
        )
        .bind(&po.id)
        .bind(&po.name)
        .bind(&po.kind)
        .bind(&po.tree_json)
        .bind(&po.output_kind)
        .bind(&po.required_facts)
        .bind(&po.domain_tags)
        .bind(&po.description)
        .bind(po.version)
        .bind(po.status)
        .bind(po.created_at)
        .bind(po.updated_at)
        .bind(&po.created_by)
        .bind(&po.updated_by)
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn get_set(&self, ctx: RequestContext, name: &str) -> Result<Option<PolicySetPo>> {
        let pool = ctx.db_pool();
        let row = sqlx::query(r#"SELECT * FROM policy_sets WHERE name = ? AND status = 1 LIMIT 1"#)
            .bind(name)
            .fetch_optional(pool)
            .await?;
        Ok(row.map(|r| PolicySetPo {
            id: r.get("id"),
            name: r.get("name"),
            kind: r.get("kind"),
            tree_json: r.get("tree_json"),
            output_kind: r.get("output_kind"),
            required_facts: r.get("required_facts"),
            domain_tags: r.get("domain_tags"),
            description: r.get("description"),
            version: r.get("version"),
            status: r.get("status"),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
            created_by: r.get("created_by"),
            updated_by: r.get("updated_by"),
        }))
    }

    async fn disable_set(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool> {
        let rows = sqlx::query(
            r#"UPDATE policy_sets SET status = 0, updated_at = ?, updated_by = ? WHERE name = ? AND status = 1"#,
        )
        .bind(common::constants::utils::current_timestamp_ms())
        .bind(updated_by)
        .bind(name)
        .execute(ctx.db_pool())
        .await?;
        Ok(rows.rows_affected() > 0)
    }

    async fn load_snapshot(&self, ctx: RequestContext) -> Result<PolicyConfigSnapshot> {
        let pool = ctx.db_pool();

        let def_rows = sqlx::query(r#"SELECT * FROM policy_definitions WHERE status = 1"#)
            .fetch_all(pool)
            .await?;
        let definitions = def_rows
            .iter()
            .map(|r| PolicyDefinitionPo {
                id: r.get("id"),
                name: r.get("name"),
                kind: r.get("kind"),
                params_json: r.get("params_json"),
                required_facts: r.get("required_facts"),
                domain_tags: r.get("domain_tags"),
                description: r.get("description"),
                version: r.get("version"),
                status: r.get("status"),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
                created_by: r.get("created_by"),
                updated_by: r.get("updated_by"),
            })
            .collect();

        let frag_rows = sqlx::query(r#"SELECT * FROM rule_fragments WHERE status = 1"#)
            .fetch_all(pool)
            .await?;
        let fragments = frag_rows
            .iter()
            .map(|r| RuleFragmentPo {
                id: r.get("id"),
                name: r.get("name"),
                kind: r.get("kind"),
                tree_json: r.get("tree_json"),
                required_facts: r.get("required_facts"),
                domain_tags: r.get("domain_tags"),
                description: r.get("description"),
                version: r.get("version"),
                status: r.get("status"),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
                created_by: r.get("created_by"),
                updated_by: r.get("updated_by"),
            })
            .collect();

        let set_rows = sqlx::query(r#"SELECT * FROM policy_sets WHERE status = 1"#)
            .fetch_all(pool)
            .await?;
        let sets = set_rows
            .iter()
            .map(|r| PolicySetPo {
                id: r.get("id"),
                name: r.get("name"),
                kind: r.get("kind"),
                tree_json: r.get("tree_json"),
                output_kind: r.get("output_kind"),
                required_facts: r.get("required_facts"),
                domain_tags: r.get("domain_tags"),
                description: r.get("description"),
                version: r.get("version"),
                status: r.get("status"),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
                created_by: r.get("created_by"),
                updated_by: r.get("updated_by"),
            })
            .collect();

        Ok(PolicyConfigSnapshot {
            definitions,
            fragments,
            sets,
        })
    }

    async fn seed_if_absent(
        &self,
        ctx: RequestContext,
        snapshot: &PolicyConfigSnapshot,
    ) -> Result<usize> {
        let pool = ctx.db_pool();
        let mut inserted = 0;

        // 只补缺失：ON CONFLICT(name) DO NOTHING。
        // 与内置工具的强制覆盖相反——DB 是策略的源头，用户手改必须保留。
        for po in &snapshot.definitions {
            let rows = sqlx::query(
                r#"
                INSERT INTO policy_definitions (
                    id, name, kind, params_json, required_facts, domain_tags,
                    description, version, status, created_at, updated_at, created_by, updated_by
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(name) DO NOTHING
                "#,
            )
            .bind(&po.id)
            .bind(&po.name)
            .bind(&po.kind)
            .bind(&po.params_json)
            .bind(&po.required_facts)
            .bind(&po.domain_tags)
            .bind(&po.description)
            .bind(po.version)
            .bind(po.status)
            .bind(po.created_at)
            .bind(po.updated_at)
            .bind(&po.created_by)
            .bind(&po.updated_by)
            .execute(pool)
            .await?;
            inserted += rows.rows_affected() as usize;
        }

        for po in &snapshot.fragments {
            let rows = sqlx::query(
                r#"
                INSERT INTO rule_fragments (
                    id, name, kind, tree_json, required_facts, domain_tags,
                    description, version, status, created_at, updated_at, created_by, updated_by
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(name) DO NOTHING
                "#,
            )
            .bind(&po.id)
            .bind(&po.name)
            .bind(&po.kind)
            .bind(&po.tree_json)
            .bind(&po.required_facts)
            .bind(&po.domain_tags)
            .bind(&po.description)
            .bind(po.version)
            .bind(po.status)
            .bind(po.created_at)
            .bind(po.updated_at)
            .bind(&po.created_by)
            .bind(&po.updated_by)
            .execute(pool)
            .await?;
            inserted += rows.rows_affected() as usize;
        }

        for po in &snapshot.sets {
            let rows = sqlx::query(
                r#"
                INSERT INTO policy_sets (
                    id, name, kind, tree_json, output_kind, required_facts, domain_tags,
                    description, version, status, created_at, updated_at, created_by, updated_by
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(name) DO NOTHING
                "#,
            )
            .bind(&po.id)
            .bind(&po.name)
            .bind(&po.kind)
            .bind(&po.tree_json)
            .bind(&po.output_kind)
            .bind(&po.required_facts)
            .bind(&po.domain_tags)
            .bind(&po.description)
            .bind(po.version)
            .bind(po.status)
            .bind(po.created_at)
            .bind(po.updated_at)
            .bind(&po.created_by)
            .bind(&po.updated_by)
            .execute(pool)
            .await?;
            inserted += rows.rows_affected() as usize;
        }

        Ok(inserted)
    }
}
