//! 内置默认快照
//!
//! 通过 include_str! 嵌入 default.json 与预置技能正文，无需文件系统即可使用。
//!
//! `default.json` 是**纯元信息文件**：与导出快照的 `seed.json` 同构，技能只登记
//! `package` 名，正文与附件一律不进主文件。技能包由编译期内嵌的技能文件在运行时
//! 打成，导入侧按包整包还原 —— 预置技能与导出快照走完全同一条通路，不再有
//! 「逐文件 ref_path」的专属分支。

use super::bundle;
use super::embedded;
use crate::pkg::skill_package::SkillFileEntry;
use crate::pkg::utils::fs_perm::is_script_filename;
use std::collections::HashMap;
use std::sync::OnceLock;

const DEFAULT_JSON: &str = include_str!("default.json");

/// 获取内置默认快照
///
/// 主文件里的 Agent 只写 `soul_path` 声明，正文在此按路径回填 —— 与技能「只登记
/// `package`、正文由 `embedded_skill_files` 现打」同构：主文件短小可读，运行期
/// 拿到的 `AgentDef` 形状与导出快照完全一致（`soul` 有值）。
pub fn embedded_default_snapshot() -> super::defs::SeedSnapshot {
    let mut snapshot: super::defs::SeedSnapshot =
        serde_json::from_str(DEFAULT_JSON).expect("内置 default.json 解析失败（编译期检查）");
    hydrate_agent_souls(&mut snapshot);
    snapshot
}

/// 按 `soul_path` 找到内嵌档案，抽出注入 Prompt 的正文
///
/// 找不到档案或抽不出正文直接 panic：预置 Agent 没有灵魂 = 身份缺失，
/// 属初始化前就该炸的编译期错误（漏注册 `embedded.rs` 时立刻暴露），
/// 不能退化成空字符串落库。
fn hydrate_agent_souls(snapshot: &mut super::defs::SeedSnapshot) {
    for agent in &mut snapshot.agents {
        if !agent.soul.trim().is_empty() || agent.soul_path.is_empty() {
            continue;
        }
        let expected = format!("{}{}", embedded::AGENT_REF_PREFIX, agent.id);
        if agent.soul_path.trim_end_matches('/') != expected {
            panic!(
                "预置 Agent {} 的 soul_path={} 与 id 不匹配（约定 agents/<ID>）",
                agent.id, agent.soul_path
            );
        }
        let path = format!("{expected}/profile.md");
        let content = embedded::embedded_agent_files()
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, c)| *c)
            .unwrap_or_else(|| {
                panic!(
                    "预置 Agent {} 的 profile.md 未在 embedded.rs 注册: {path}",
                    agent.id
                )
            });
        agent.soul = super::bundle::extract_injected_soul(content);
        if agent.soul.is_empty() {
            panic!("预置 Agent {} 的档案抽取后为空", agent.id);
        }
    }
}

/// 内置默认快照的技能包（key = 主文件里登记的 `package` 名）
///
/// 技能正文仍以 md 形式躺在仓库里（`seed/skills/<ID>/`，可 diff、可人工修订），
/// 这里按技能分组打成 zip：既不往仓库塞二进制产物，又让预置技能与导出快照的包
/// 格式完全一致（同一个 `pack_skill_zip`），导入侧无需分叉。
pub fn embedded_default_skill_packages() -> &'static HashMap<String, Vec<u8>> {
    static PACKAGES: OnceLock<HashMap<String, Vec<u8>>> = OnceLock::new();
    PACKAGES.get_or_init(|| {
        let mut grouped: HashMap<String, Vec<SkillFileEntry>> = HashMap::new();
        for (path, content) in embedded::embedded_skill_files() {
            // 路径形如 `skills/<技能 ID>/<包内相对路径>`；ID 与 default.json 的技能 ID 同源
            let Some(rest) = path.strip_prefix(embedded::SKILL_REF_PREFIX) else {
                continue;
            };
            let Some((skill_id, rel)) = rest.split_once('/') else {
                continue;
            };
            grouped
                .entry(skill_id.to_string())
                .or_default()
                .push(SkillFileEntry {
                    path: rel.to_string(),
                    // 当前内嵌表全是 UTF-8 文本；将来注册 include_bytes! 的二进制附件时
                    // 条目同样走这里，字节原样进包，不做解码。
                    bytes: content.as_bytes().to_vec(),
                    executable: is_script_filename(rel),
                });
        }

        let mut packages = HashMap::with_capacity(grouped.len());
        for (skill_id, entries) in grouped {
            let zip = crate::pkg::skill_package::pack_skill_zip(&entries)
                .expect("内置技能包打包失败（内存写入不应失败）");
            packages.insert(bundle::skill_package_name(&skill_id), zip);
        }
        packages
    })
}
