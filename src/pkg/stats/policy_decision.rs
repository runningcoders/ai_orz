//! 策略决策执行统计事件
//!
//! `PolicyDecisionEvent` 绑定 `policy_decision_events` 表，按「一次判定」落一条：
//! 每次 `RuleExecution::tick` 产出决策后由上层记录（命中 / 未命中都记）。
//!
//! 与 SQLite 里的 `policy_definitions.version` 语义不同：本表是**执行留痕**，
//! 供命中率、穿透率归因——对应「验证靠结果不靠审批」的换版信号。
//! `reads_json` 复用规则引擎的「读取留痕」，一石二鸟：既诊断配置漂移，
//! 又做统计归因。刷盘沿用 Stats 的批量 + 周期 flush，不阻塞决策热路径。

use super::*;
use ai_orz_macros::StatsEvent;
use common::error::Result;
use duckdb::{Connection, ToSql};
use uuid::Uuid;

#[derive(Debug, Clone, Default, StatsEvent)]
#[event_type = "policy_decision"]
pub struct PolicyDecisionEvent {
    #[timestamp]
    pub timestamp: i64,
    /// 策略集名（按此分组算命中率）
    #[tag]
    pub policy_name: String,
    /// 规则集版本号
    #[tag]
    pub rule_set_version: i64,
    /// 产出的动作 id（未命中为 None）
    #[tag]
    pub action_id: Option<String>,
    /// 是否命中（命中 = 产出了决策）
    #[tag]
    pub hit: String,
    /// 蓝图来源：db（配置中心）/ const（代码常量）/ unknown（非规则集策略）
    #[tag]
    pub source: String,
    /// 裁决现场的关键摘要（round / elapsed / tokens / errors）
    #[tag]
    pub summary: String,
    /// 本帧实际读取的 fact key / policy id（JSON 数组）
    #[tag]
    pub reads_json: String,
    /// 反馈：success / failure / pending（成败归因，事后回填）
    #[tag]
    pub feedback: String,
    /// 域标签
    #[tag]
    pub domain: Option<String>,
    /// 每次判定记 1
    #[metric]
    pub decision_count: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PolicyDecisionStatTable;

impl StatTable<PolicyDecisionEvent> for PolicyDecisionStatTable {
    fn table_name(&self) -> &str {
        "policy_decision_events"
    }

    fn is_dedicated_table(&self) -> bool {
        true
    }

    fn create_table(&self, conn: &mut Connection) -> Result<()> {
        let sql = r#"
            CREATE TABLE IF NOT EXISTS policy_decision_events (
                id UUID PRIMARY KEY,
                timestamp BIGINT,
                policy_name VARCHAR,
                rule_set_version BIGINT,
                action_id VARCHAR,
                hit VARCHAR,
                source VARCHAR,
                summary VARCHAR,
                reads_json VARCHAR,
                feedback VARCHAR,
                domain VARCHAR,
                decision_count BIGINT
            );
        "#;
        conn.execute(sql, []).map_err(|e| {
            common::error::Error::internal(format!(
                "Failed to create policy_decision_events table: {}",
                e
            ))
        })?;
        // 兼容已有库：CREATE IF NOT EXISTS 不会给老表补列。
        // 四个新增/易缺列都列进来——否则 insert_event 会因缺列整批失败。
        for (column, ddl_type) in [
            ("rule_set_version", "BIGINT"),
            ("source", "VARCHAR"),
            ("summary", "VARCHAR"),
            ("reads_json", "VARCHAR"),
        ] {
            let alter = format!(
                "ALTER TABLE policy_decision_events ADD COLUMN IF NOT EXISTS {column} {ddl_type}"
            );
            conn.execute(&alter, []).map_err(|e| {
                common::error::Error::internal(format!(
                    "Failed to migrate policy_decision_events: {}",
                    e
                ))
            })?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_policy_decision_name_time \
             ON policy_decision_events (policy_name, timestamp)",
            [],
        )
        .map_err(|e| {
            common::error::Error::internal(format!(
                "Failed to create policy_decision_events index: {}",
                e
            ))
        })?;
        Ok(())
    }

    fn insert_event(&self, conn: &mut Connection, event: &PolicyDecisionEvent) -> Result<()> {
        let id = Uuid::now_v7();
        let sql = r#"
            INSERT INTO policy_decision_events (
                id, timestamp, policy_name, rule_set_version, action_id,
                hit, source, summary, reads_json, feedback, domain, decision_count
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?);
        "#;
        conn.execute(
            sql,
            [
                &id.to_string() as &dyn ToSql,
                &event.timestamp as &dyn ToSql,
                &event.policy_name as &dyn ToSql,
                &event.rule_set_version as &dyn ToSql,
                &event.action_id as &dyn ToSql,
                &event.hit as &dyn ToSql,
                &event.source as &dyn ToSql,
                &event.summary as &dyn ToSql,
                &event.reads_json as &dyn ToSql,
                &event.feedback as &dyn ToSql,
                &event.domain as &dyn ToSql,
                &event.decision_count as &dyn ToSql,
            ],
        )
        .map_err(|e| {
            common::error::Error::internal(format!("Failed to insert policy decision event: {}", e))
        })?;
        Ok(())
    }

    fn bulk_insert_events(
        &self,
        conn: &mut Connection,
        events: &[PolicyDecisionEvent],
    ) -> Result<()> {
        for event in events {
            self.insert_event(conn, event)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_decision_event_table_roundtrip() {
        let table = PolicyDecisionStatTable;
        let mut conn = Connection::open_in_memory().unwrap();
        table.create_table(&mut conn).unwrap();

        let event = PolicyDecisionEvent {
            timestamp: 1_700_000_000_000,
            policy_name: "think_loop_stop".to_string(),
            rule_set_version: 3,
            action_id: Some("stop".to_string()),
            hit: "true".to_string(),
            source: "db".to_string(),
            summary: "round=2, elapsed=3s, tokens=100, errors=0".to_string(),
            reads_json: r#"["rounds","elapsed_secs"]"#.to_string(),
            feedback: "pending".to_string(),
            domain: Some("runtime".to_string()),
            decision_count: 1,
        };
        table.insert_event(&mut conn, &event).unwrap();

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM policy_decision_events WHERE policy_name = 'think_loop_stop'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);

        // 字段值回查：只断言 COUNT 无法发现投影错位或字段漏填
        let row: (i64, String, Option<String>, String, String, String, i64) = conn
            .query_row(
                "SELECT timestamp, source, action_id, hit, summary, reads_json, rule_set_version \
                 FROM policy_decision_events WHERE policy_name = 'think_loop_stop'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(row.0, event.timestamp);
        assert_eq!(row.1, "db");
        assert_eq!(row.2, Some("stop".to_string()));
        assert_eq!(row.3, "true");
        assert_eq!(row.4, "round=2, elapsed=3s, tokens=100, errors=0");
        assert_eq!(row.5, r#"["rounds","elapsed_secs"]"#);
        assert_eq!(row.6, 3);
    }

    #[test]
    fn legacy_table_without_new_columns_is_migrated() {
        let table = PolicyDecisionStatTable;
        let mut conn = Connection::open_in_memory().unwrap();
        // 模拟尚未加 source/summary/version/reads_json 的历史表
        conn.execute(
            "CREATE TABLE policy_decision_events (
                id UUID PRIMARY KEY,
                timestamp BIGINT,
                policy_name VARCHAR,
                action_id VARCHAR,
                hit VARCHAR,
                feedback VARCHAR,
                domain VARCHAR,
                decision_count BIGINT
            )",
            [],
        )
        .unwrap();
        table.create_table(&mut conn).unwrap();

        let event = PolicyDecisionEvent {
            timestamp: 1,
            policy_name: "legacy".to_string(),
            rule_set_version: 7,
            action_id: None,
            hit: "false".to_string(),
            source: "const".to_string(),
            summary: "round=1, elapsed=0s, tokens=0, errors=0".to_string(),
            reads_json: r#"["cfg.timeout_secs"]"#.to_string(),
            feedback: "pending".to_string(),
            domain: None,
            decision_count: 1,
        };
        table.insert_event(&mut conn, &event).unwrap();

        let row: (i64, String, String) = conn
            .query_row(
                "SELECT rule_set_version, source, reads_json FROM policy_decision_events",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row.0, 7);
        assert_eq!(row.1, "const");
        assert_eq!(row.2, r#"["cfg.timeout_secs"]"#);
    }
}
