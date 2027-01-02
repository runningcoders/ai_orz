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
| `Trae` | `-s read-only` | `-s workspace-write` | `-s danger-full-access`（argv 层已实测合法；行为层待权益恢复后确认） |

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

## 三、权限字段只有一个：`permission_tier`

口径（AMan 2027-01-02 拍板）：旧四个厂商权限字段
`permission_mode` / `sandbox` / `approval_policy` / `dangerously_skip_permissions`
**不做兼容、已从 `ExternalCliOptions` 直接删除**（连同注释与推断逻辑），
现网 18 个 Agent 全是 Local、无外置 CLI 实例 ⇒ 无存量数据要迁移；
前端由 T4 单同步改。**没有兼容层，也没有任何推断分支**
（原 `effective_tier` 一并删除）。

档位解析只剩一条规则，就写在 `push_cli_options` 里：

1. `options.permission_tier` 有值 → 用它；
2. 未指定 → `DEFAULT_PERMISSION_TIER` = `WorkspaceWrite`（最小可用，不是放行）。

没有第二条路径能让厂商参数绕过档位：契约里根本没有那些键了。
serde 默认忽略未知键，旧前端发来的旧字段会被丢弃而不会放大档位
（守卫单测 `vendor_permission_fields_are_gone_from_contract_and_cannot_widen_tier`
同时断言 JSON Schema 的 properties 与序列化输出里都不含四个旧字段名）。

## 四、行为变更（需知会）

1. **WorkBuddy 前缀去掉写死的 `-y`**：`workbuddy_code_invocation` 的前缀由
   `["-p", "-y"]` 改为 `["-p"]`；`-y` 只在 `FullAccess` 档由 `tier_args` 产出。
   默认档（未指定档位）从「全放行」收紧为「工作区可写」（`--sandbox`）。
2. **旧四字段直接删除**（不兼容）：`permission_mode` / `sandbox` /
   `approval_policy` / `dangerously_skip_permissions` 从 `ExternalCliOptions` 移除，
   权限参数一律由 `tier_args(flavor, options.permission_tier.unwrap_or(DEFAULT_PERMISSION_TIER))`
   产出。
3. **Trae 默认档新增显式 `-s workspace-write`**（此前无 `-s`，依赖 Trae 自身默认）。
4. **GenericCli 不受影响**（不产出任何档位参数）。
