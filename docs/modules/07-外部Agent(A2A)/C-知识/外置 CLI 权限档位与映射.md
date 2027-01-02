# 外置 CLI 权限档位与各 CLI 映射

> 业务层只认标准权限档位（`common::enums::PermissionTier`），协议层
> `src/pkg/external_agent/presets.rs::tier_args` 把档位翻译成各 CLI 的参数组合。
> 与音色映射（`VoiceStyle` → 各 TTS 厂商音色）同构。

<cite>
**本文引用的文件**
- [权限档位枚举](common/src/enums/permission_tier.rs)
- [ExternalCliOptions DTO](common/src/api/external_agent.rs)
- [协议参数拼装](src/pkg/external_agent/presets.rs)
- [权限映射完整性测试](src/pkg/external_agent/presets_tests.rs)
</cite>

## 一、标准档位（common）

`PermissionTier` 三档，`#[serde(rename_all = "snake_case")]`，线缆编码：

| 变体 | 线缆编码 | 展示名 | 语义 |
| --- | --- | --- | --- |
| `ReadOnly` | `read_only` | 只读审阅 | 不得产出任何放行类参数 |
| `WorkspaceWrite` | `workspace_write` | 工作区可写（默认档） | 限定工作区修改 |
| `FullAccess` | `full_access` | 完全放行 | 跳过全部权限确认（高危，仅隔离环境） |

`PermissionTier::ALL` 为前端选项顺序与完整性测试的单一来源；`code()` / `label()` /
`from_code()` / `ALL` 与 `VoiceStyle` 同构。

## 二、外部协议层的映射（`pkg/external_agent`）

`tier_args(flavor, tier) -> Vec<String>` 按 `CliFlavor` 分支、无兜底臂（新增档位或 CLI 家族时
编译器强制补映射）：

| 家族 | `ReadOnly` | `WorkspaceWrite`（默认） | `FullAccess` |
| --- | --- | --- | --- |
| `Codex` | `-s read-only` | `-s workspace-write` | `--dangerously-bypass-approvals-and-sandbox` |
| `Claude` | `--permission-mode plan` | `--permission-mode acceptEdits` | `--dangerously-skip-permissions` |
| `WorkBuddy` | `--permission-mode plan --sandbox` | `--sandbox` | `-y` |
| `Trae` | `-s read-only` | `-s workspace-write` | `-s danger-full-access`（未实测，待真机验证） |

`GenericCli` 不认识厂商参数（args 原样透传），不在映射表内。

### 完整性测试

`every_cli_flavor_maps_every_permission_tier`（`presets_tests.rs`）：遍历
`ALL_CLI_FLAVORS × PermissionTier::ALL`（4 × 3 = 12 组），逐组断言：

1. 映射结果非空、无空参数（漏配 = 失败）；
2. `ReadOnly` 档不得产出任何 `PERMISSIVE_ARGS` 中的放行类参数
   （`-y` / `--dangerously-skip-permissions` /
   `--dangerously-bypass-approvals-and-sandbox` / `bypassPermissions` /
   `danger-full-access`）。

另有 `read_only_tier_never_yields_permissive_args_in_invocation`（在真实
`codex_invocation` / `claude_code_invocation` / `workbuddy_code_invocation` /
`trae_invocation` 结果上再断言一遍）与
`full_access_tier_yields_permissive_args_for_every_flavor`。

## 三、旧字段兼容（双轨读、单轨写）

`ExternalCliOptions` 新增 `permission_tier: Option<PermissionTier>`。旧四字段
`permission_mode` / `sandbox` / `approval_policy` / `dangerously_skip_permissions`
**保留可反序列化**（前端未改造仍可继续提交），但**不再原样透传**到 argv。

生效档位由 `effective_tier(options)` 收口：

1. `permission_tier` 有值 → 直接用它；
2. 否则从旧字段推断：
   - `dangerously_skip_permissions == true` → `FullAccess`；
   - `permission_mode == "bypassPermissions"` → `FullAccess`；
   - `sandbox == "read-only"` 或 `permission_mode == "plan"` → `ReadOnly`；
   - 其余（含旧默认 Codex `workspace-write` / Claude `acceptEdits`）→ `WorkspaceWrite`；
   - `approval_policy` 只影响审批节奏，不改变可写范围，**不参与档位推断**。

## 四、行为变更（需知会）

1. **WorkBuddy 前缀去掉写死的 `-y`**：`workbuddy_code_invocation` 的前缀由
   `["-p", "-y"]` 改为 `["-p"]`；`-y` 只在 `FullAccess` 档由 `tier_args` 产出。
   默认档（未指定档位）从「全放行」收紧为「工作区可写」（`--sandbox`）。
2. **旧四字段不再原样透传**：`permission_mode` / `sandbox` 改为先推断档位、再由档位
   统一产出参数；`approval_policy` 不再透传 `-a`（Codex）。
3. **Trae 默认档新增显式 `-s workspace-write`**（此前无 `-s`，依赖 Trae 自身默认）。
4. **GenericCli 不受影响**（不产出任何档位参数）。
