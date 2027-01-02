//! 外置 CLI 权限档位（平台标准业务档位）
//!
//! # 业务标准档位 vs 厂商权限参数
//!
//! 业务层（API DTO / 前端表单 / Agent 配置）只表达**语义档位**
//! （「只读审阅」「工作区可写」「完全放行」），不出现任何厂商权限参数
//! （`acceptEdits` / `read-only` / `-y` / `--dangerously-skip-permissions`）。
//! 具体 argv 由协议层翻译：`pkg::external_agent::presets::tier_args` 按
//! [`CliFlavor`] 把档位映射为下游参数组合，与 `VoiceStyle` → 各 TTS 厂商音色
//! 的映射同构。
//!
//! 这样切换或新增下游 CLI 时：
//! - Agent 配置不需要改（标准档位仍然有效）；
//! - 翻译表随协议层新增 CLI 家族而扩展，上层 DTO、存储、前端选项一处不动；
//! - 「漏配 = 默认放行」被完整性测试 `every_cli_flavor_maps_every_permission_tier`
//!   与「只读档不得产出放行参数」的断言挡住。
//!
//! 未来新增标准档位：在此枚举追加变体 + 在协议层 `tier_args` 的 match 补映射
//! （无兜底臂，编译器强制回答）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 外置 CLI 权限档位：平台标准业务档位
///
/// 序列化为 snake_case 字符串（如 `"workspace_write"`），前后端与持久化共用同一份。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionTier {
    /// 只读审阅：不得产出任何放行类参数
    ReadOnly,
    /// 工作区可写（默认档）：限定在工作区内修改，不放行主机
    WorkspaceWrite,
    /// 完全放行：跳过全部权限确认（高危，仅隔离环境）
    FullAccess,
}

impl PermissionTier {
    /// 全部标准档位（前端选项顺序以此为准）
    pub const ALL: &'static [PermissionTier] = &[
        PermissionTier::ReadOnly,
        PermissionTier::WorkspaceWrite,
        PermissionTier::FullAccess,
    ];

    /// 线缆编码（与 serde snake_case 表示一致，供前端 select 值用）
    pub const fn code(self) -> &'static str {
        match self {
            PermissionTier::ReadOnly => "read_only",
            PermissionTier::WorkspaceWrite => "workspace_write",
            PermissionTier::FullAccess => "full_access",
        }
    }

    /// 中文展示名（前端选项文案）
    pub const fn label(self) -> &'static str {
        match self {
            PermissionTier::ReadOnly => "只读审阅",
            PermissionTier::WorkspaceWrite => "工作区可写",
            PermissionTier::FullAccess => "完全放行",
        }
    }

    /// 从线缆编码解析（空串/未知值 → `None`）
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.code() == code)
    }
}

#[cfg(test)]
mod permission_tier_tests {
    use super::*;

    /// 编码/展示名一一对应，且 serde 线缆表示与 `code()` 完全一致
    #[test]
    fn code_label_and_serde_stay_in_sync() {
        let mut codes: Vec<&str> = Vec::new();
        for &tier in PermissionTier::ALL {
            assert_eq!(PermissionTier::from_code(tier.code()), Some(tier));
            assert!(!tier.label().is_empty());
            let json = serde_json::to_string(&tier).unwrap();
            assert_eq!(json, format!("\"{}\"", tier.code()));
            let parsed: PermissionTier = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, tier);
            codes.push(tier.code());
        }
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), PermissionTier::ALL.len(), "线缆编码不得重复");
        assert_eq!(PermissionTier::from_code(""), None);
        assert_eq!(PermissionTier::from_code("unknown"), None);
    }
}
