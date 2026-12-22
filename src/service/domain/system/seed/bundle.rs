//! 快照压缩包（bundle）打包 / 解包
//!
//! 快照产物是一个 zip：
//! - `seed.json`（主文件：组织 / 用户 / Provider / Agent / 技能元信息 / 词表 /
//!   策略 / MCP / 工具 / 渠道）
//! - `skills/<skill_id>.zip`（每个技能一个技能包，保真附件字节与可执行位）
//! - `agents/<agent_id>.zip`（每个 Agent 一个档案包，内含 `profile.md` 灵魂正文）
//!
//! **为什么正文一律进包、不进主文件**：附件可以是图片 / 二进制可执行件，按 UTF-8
//! 读必然失败（旧实现静默降级成空），base64 内嵌又让主文件膨胀到不可读、且丢掉
//! unix mode。Agent 灵魂与技能正文同构：主文件只声明位置，正文随包走。
//!
//! 2.0.0 起**不兼容旧格式**：`read_bundle` 对版本号做严格校验，读完包后按
//! `soul_path` 从 Agent 档案包回填 `AgentDef.soul`（运行期派生值，不落主文件）。

use crate::service::domain::system::seed::defs::SeedSnapshot;
use common::error::{Error, Result};
use std::collections::HashMap;
use std::io::{Cursor, Read, Write};

/// 主文件在压缩包内的固定条目名
pub const SEED_MANIFEST: &str = "seed.json";
/// 技能包在压缩包内的目录前缀
pub const SKILL_PACKAGE_DIR: &str = "skills/";
/// Agent 档案包在压缩包内的目录前缀
pub const AGENT_PACKAGE_DIR: &str = "agents/";
/// Agent 档案包内的灵魂正文文件名
pub const AGENT_PROFILE_FILE: &str = "profile.md";

/// 技能包名（由 skill_id 确定性推导，主文件与打包侧共用）
pub fn skill_package_name(skill_id: &str) -> String {
    format!("{}{}.zip", SKILL_PACKAGE_DIR, skill_id)
}

/// Agent 档案包名（由 agent_id 确定性推导，主文件 `soul_path` 与打包侧共用）
pub fn agent_package_name(agent_id: &str) -> String {
    format!("{}{}.zip", AGENT_PACKAGE_DIR, agent_id)
}

/// Agent 灵魂档案的声明路径（主文件 `AgentDef.soul_path` 的约定形态）
pub fn agent_soul_path(agent_id: &str) -> String {
    format!("{}{}", AGENT_PACKAGE_DIR, agent_id)
}

/// 快照包（名称 = 压缩包内相对路径，bytes = 子包 zip 字节）
///
/// 技能包与 Agent 档案包共用同一形状；打包格式本体（`SkillFileEntry` /
/// `pack_skill_zip`）在 `pkg::skill_package`。
pub struct BundlePackage {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// 组装 Agent 档案包（单文件 `profile.md`，正文 = 标题 + 灵魂）
///
/// 标题用 Agent 名：解包后人类可读，导入侧按「去掉 H1 与空行」抽注入正文，
/// 与内置档案走同一套抽取规则（[`extract_injected_soul`]）。
pub fn build_agent_package(agent_id: &str, agent_name: &str, soul: &str) -> Result<BundlePackage> {
    let body = format!("# {}\n\n{}", agent_name.trim(), soul.trim());
    let bytes =
        crate::pkg::skill_package::pack_skill_zip(&[crate::pkg::skill_package::SkillFileEntry {
            path: AGENT_PROFILE_FILE.to_string(),
            bytes: body.into_bytes(),
            executable: false,
        }])?;
    Ok(BundlePackage {
        name: agent_package_name(agent_id),
        bytes,
    })
}

/// 从 Agent 档案正文抽注入段：**只去掉档案标题（第一行 H1），其余整份进 soul**
///
/// 档案里只放行为说明（使命 / 说话方式 / 决策链 / 边界 / 示例），
/// 名字与 description 由主文件的声明字段承载，不在这里重复。
///
/// 注意只吃**第一行** H1：用户灵魂正文里自带的 `# 角色`、`## 使命` 这类标题必须
/// 原样保留，否则「导出 → 导入」会静默改写灵魂（导出时状态是 `# 名字` + 正文）。
/// 返回空串表示档案没有有效正文（调用方各自决定 panic 还是接受）。
pub fn extract_injected_soul(content: &str) -> String {
    let mut lines = content
        .lines()
        .skip_while(|line| line.trim().is_empty())
        .peekable();
    if lines.peek().is_some_and(|line| line.starts_with("# ")) {
        lines.next();
    }
    lines.collect::<Vec<_>>().join("\n").trim().to_string()
}

/// 读取 Agent 档案包内的 `profile.md` 正文
pub fn read_agent_profile(package: &[u8]) -> Result<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(package))
        .map_err(|e| Error::bad_request(format!("Agent 档案包解包失败: {}", e)))?;
    let mut file = archive
        .by_name(AGENT_PROFILE_FILE)
        .map_err(|_| Error::bad_request(format!("Agent 档案包内缺少 {}", AGENT_PROFILE_FILE)))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)
        .map_err(|e| Error::bad_request(format!("{} 读取失败: {}", AGENT_PROFILE_FILE, e)))?;
    String::from_utf8(buf)
        .map_err(|e| Error::bad_request(format!("{} 不是合法 UTF-8: {}", AGENT_PROFILE_FILE, e)))
}

/// 组装整体压缩包：主文件 + 各子包（技能包 / Agent 档案包）
pub fn build_bundle(snapshot: &SeedSnapshot, packages: &[BundlePackage]) -> Result<Vec<u8>> {
    let manifest = serde_json::to_string_pretty(snapshot)
        .map_err(|e| Error::internal(format!("快照序列化失败: {}", e)))?;

    let mut buf = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(Cursor::new(&mut buf));
        let opts = || {
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o644)
        };
        writer
            .start_file(SEED_MANIFEST, opts())
            .map_err(|e| Error::internal(format!("快照主文件写入失败: {}", e)))?;
        writer
            .write_all(manifest.as_bytes())
            .map_err(|e| Error::internal(format!("快照主文件写入失败: {}", e)))?;

        for pkg in packages {
            writer
                .start_file(pkg.name.clone(), opts())
                .map_err(|e| Error::internal(format!("快照子包 {} 写入失败: {}", pkg.name, e)))?;
            writer
                .write_all(&pkg.bytes)
                .map_err(|e| Error::internal(format!("快照子包 {} 写入失败: {}", pkg.name, e)))?;
        }
        writer
            .finish()
            .map_err(|e| Error::internal(format!("快照压缩包封口失败: {}", e)))?;
    }
    Ok(buf)
}

/// 拆包：返回主文件快照 + 子包 map（key = 压缩包内相对路径）
///
/// 不落盘、不按 zip 内条目名建目录——子包字节交给各自导入通路
/// （技能侧有文件名白名单与预算护栏），规避 zip slip。
///
/// 版本校验与灵魂回填都在这里做：任何读包入口（导入 / diff / 预览）
/// 拿到的快照都是「可直接落库」的完整形态，避免下游各自补一遍。
pub fn read_bundle(bytes: &[u8]) -> Result<(SeedSnapshot, HashMap<String, Vec<u8>>)> {
    let manifest = read_manifest(bytes)?;
    let mut snapshot: SeedSnapshot = serde_json::from_str(&manifest)
        .map_err(|e| Error::bad_request(format!("快照主文件解析失败: {}", e)))?;
    ensure_current_version(&snapshot)?;

    let mut packages = HashMap::new();
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| Error::bad_request(format!("快照压缩包解包失败: {}", e)))?;
    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| Error::bad_request(format!("压缩包条目读取失败: {}", e)))?;
        let name = file.name().to_string();
        if file.is_dir() || name == SEED_MANIFEST {
            continue;
        }
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)
            .map_err(|e| Error::bad_request(format!("压缩包条目 {} 读取失败: {}", name, e)))?;
        packages.insert(name, buf);
    }

    hydrate_agent_souls(&mut snapshot, &packages)?;
    Ok((snapshot, packages))
}

/// 只读主文件（预览 / diff 用，不加载子包）
pub fn read_manifest(bytes: &[u8]) -> Result<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| Error::bad_request(format!("快照压缩包解包失败: {}", e)))?;
    let mut file = archive
        .by_name(SEED_MANIFEST)
        .map_err(|_| Error::bad_request(format!("压缩包内缺少 {}", SEED_MANIFEST)))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)
        .map_err(|e| Error::bad_request(format!("{} 读取失败: {}", SEED_MANIFEST, e)))?;
    String::from_utf8(buf)
        .map_err(|e| Error::bad_request(format!("{} 不是合法 UTF-8: {}", SEED_MANIFEST, e)))
}

/// 版本闸门：只接受当前格式版本
///
/// 旧格式（1.x）把 Agent 灵魂内联在主文件、且没有策略 / MCP / 工具 / 渠道段，
/// 若放行会静默丢数据。测试阶段没有任何存量包袱，直接拒收并提示重新导出。
pub fn ensure_current_version(snapshot: &SeedSnapshot) -> Result<()> {
    if snapshot.version == SeedSnapshot::CURRENT_VERSION {
        return Ok(());
    }
    Err(Error::bad_request(format!(
        "快照格式版本 {} 不受支持（当前仅支持 {}）：旧格式已不再兼容，请用当前版本系统重新导出",
        snapshot.version,
        SeedSnapshot::CURRENT_VERSION
    )))
}

/// 按 `soul_path` 从 Agent 档案包回填灵魂正文
///
/// 主文件不承载正文（`AgentDef.soul` 序列化时跳过），所以缺包 / 缺 `profile.md`
/// 必须是硬错误：静默导入空灵魂 = Agent 身份缺失，比导入失败更难排查。
/// 但**正文为空本身是允许的**（用户自建 Agent 可以没有灵魂；预置 Agent 的非空
/// 由 `default.rs` 的编译期 panic 保证），这里不额外收紧。
fn hydrate_agent_souls(
    snapshot: &mut SeedSnapshot,
    packages: &HashMap<String, Vec<u8>>,
) -> Result<()> {
    for agent in &mut snapshot.agents {
        if !agent.soul.trim().is_empty() {
            continue;
        }
        let expected = agent_soul_path(&agent.id);
        if agent.soul_path.trim_end_matches('/') != expected {
            return Err(Error::bad_request(format!(
                "Agent {} 的 soul_path 必须为 {}（实际: {}）",
                agent.id, expected, agent.soul_path
            )));
        }
        let package_name = agent_package_name(&agent.id);
        let package = packages.get(&package_name).ok_or_else(|| {
            Error::bad_request(format!(
                "快照缺少 Agent 档案包 {}（Agent {}）：压缩包可能已损坏，请重新导出",
                package_name, agent.id
            ))
        })?;
        let profile = read_agent_profile(package)?;
        agent.soul = extract_injected_soul(&profile);
    }
    Ok(())
}
