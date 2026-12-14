<!-- 本文件由 tools/wiki_index.py 自动生成，请勿手工编辑；改内容请改源文件后跑 `make wiki-index` -->

# 06-工具与技能

> 模块索引。A = 设计（为什么）/ B = 落地方案（要去哪）/ C = 知识（是什么）。
>
> 本文件自动生成：改内容请改源文件后跑 `make wiki-index`。

本模块共 78 篇：A 设计 12 · B 落地方案 14 · C 知识 52。

## A 设计（design）

- [HTTP Tool Runtime 设计文档](<A-设计/builtins_http_tool_design.md>) — `已废弃`
- [通用 Builtin 工具设计 - 文件读写 & HTTP Fetch](<A-设计/generic_builtin_tools_design.md>) — `已废弃`
- [工具注册宏设计文档](<A-设计/handler_tool_registration_macro.md>) — `已废弃`
- [MCP Tool Runtime 设计文档](<A-设计/mcp_tool_design.md>) — `已废弃`
- [技能系统设计文档](<A-设计/skill_design.md>) — `已废弃`
- [技能导入方式扩展与统一导入框架设计](<A-设计/skill_import_methods_design.md>) — `草案`
- [技能系统增强（tag 过滤 + 技能包 + 唤醒注入）设计](<A-设计/skill_system_enhancement_design.md>) — `已废弃`
- [共享工具凭据增强器设计（MCP / HTTP 工具接入身份凭证体系）](<A-设计/tool_credential_requirement_design.md>) — `现行`
- [ai_orz 工具模块设计与开发总结](<A-设计/tool_design.md>) — `已废弃`
- [工具输出三分边界设计（运行时输出 / 最终结果 / 产物）](<A-设计/tool_output_boundary_design.md>) — `现行`
- [工具壳与子命令设计（HTTP / MCP 一壳多 action）](<A-设计/tool_shell_subcommand_design.md>) — `现行`
- [网络搜索与浏览器工具设计](<A-设计/web_search_and_browser_tools_design.md>) — `现行`

## B 落地方案（plan）

- [Tool/Skill 搜索式安装 Implementation Plan](<B-落地方案/ToolSkill 搜索式安装（执行蓝图）.md>) — `已完成`
- [generate_http_handler 宏 (true, true) 分支修复 Implementation Plan](<B-落地方案/generate_http_handler 宏 (true, true) 分支修复（执行蓝图）.md>) — `已完成`
- [generate_http_handler 宏 path 参数解析修复 Implementation Plan](<B-落地方案/generate_http_handler 宏 path 参数解析修复（执行蓝图）.md>) — `已完成`
- [共享工具凭据增强器落地](<B-落地方案/共享工具凭据增强器落地.md>) — `已完成`
- [技能列表显示修复与技能同步过期处理 实现计划](<B-落地方案/技能列表显示修复与技能同步过期处理 实现计划（执行蓝图）.md>) — `已完成`
- [技能列表显示修复与技能同步过期处理](<B-落地方案/技能列表显示修复与技能同步过期处理.md>) — `已完成`
- [技能导入方式扩展与统一导入框架落地](<B-落地方案/技能导入方式扩展与统一导入框架落地.md>) — `草案`
- [文档路径引用统一化 + DocLinkClassifier 通用组件 Implementation Plan (v2)](<B-落地方案/文档路径引用统一化 + DocLinkClassifier 通用组件 Implementation Plan (v2)（执行蓝图）.md>) — `已完成`
- [文档链接统一与DocLinkClassifier工具链](<B-落地方案/文档链接统一与DocLinkClassifier工具链.md>) — `已完成`
- [浏览器工具与环境就绪提示（阶段二：browser + tool_readiness）](<B-落地方案/浏览器工具与环境就绪提示.md>) — `进行中`
- [统一工具调用与装饰器收敛 Implementation Plan](<B-落地方案/统一工具调用与装饰器收敛（执行蓝图）.md>) — `已完成`
- [网络搜索工具（阶段一：tavily_search）](<B-落地方案/网络搜索工具.md>) — `草案`
- [统一后台进程管理 + shell_exec 超时移交修复](<B-落地方案/进程管理与shell_exec修复.md>) — `已完成`
- [预置基础技能导入重构](<B-落地方案/预置基础技能导入重构.md>) — `已完成`

## C 知识（wiki）

- [Agent 关联全景与工具技能分组装配：三分组互斥去重 + 专业领域打包复用 + 按需装配](<C-知识/Agent 关联全景与工具技能分组装配：三分组互斥去重 + 专业领域打包复用 + 按需装配/Agent 关联全景与工具技能分组装配：三分组互斥去重 + 专业领域打包复用 + 按需装配.md>)
- [DocLinkClassifier 通用分类器 + docs_lint 二进制门禁 + docs_migrate 迁移脚本工具链](<C-知识/DocLinkClassifier 通用分类器 + docs_lint 二进制门禁 + docs_migrate 迁移脚本工具链/DocLinkClassifier 通用分类器 + docs_lint 二进制门禁 + docs_migrate 迁移脚本工具链.md>)
- [GitHub 集成：gh_cli 内置 Builtin 工具 + 凭证 CRUD API + 前端凭证管理页](<C-知识/GitHub 集成：gh_cli 内置 Builtin 工具 + 凭证 CRUD API + 前端凭证管理页/GitHub 集成：gh_cli 内置 Builtin 工具 + 凭证 CRUD API + 前端凭证管理页.md>)
- [HTTP 客户端工具](<C-知识/HTTP 客户端工具.md>)
- [HTTP 工具（框架层）](<C-知识/HTTP 工具.md>)
- [HTTP 工具创建表单限定 method 白名单为 GET/POST](<C-知识/HTTP 工具创建表单限定 method 白名单为 GET_POST/HTTP 工具创建表单限定 method 白名单为 GET_POST.md>)
- [HTTP请求工具](<C-知识/HTTP请求工具.md>)
- [MCP 协议工具](<C-知识/MCP 协议工具.md>)
- [MCP 工具集成（代码落地层）](<C-知识/MCP 工具集成.md>)
- [MCP 服务器集成](<C-知识/MCP 服务器集成.md>)
- [Shell 工具全链路：shell_exec 内置执行 + shell_policy 策略拦截 + shell_tool 声明式注册](<C-知识/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行.md>)
- [Shell 执行工具 (shell_exec)](<C-知识/Shell 执行工具 (shell_exec).md>)
- [Shell 执行工具（业务功能层）](<C-知识/Shell 执行工具.md>)
- [Shell执行工具](<C-知识/Shell执行工具.md>)
- [§1 概述（一句话定位 + 解决什么问题）](<C-知识/Skill 系统增强：5 套 TEMPLATE 预置包 + install_skill_pack 幂等 Tag 分发 + Agent 入职绑定 + Prompt Token 熔断/Skill 系统增强：5 套 TEMPLATE 预置包 + install_skill_pack 幂等 Tag 分发 + Agent 入职绑定 + Prompt Token 熔断.md>)
- [Tool 维度统计](<C-知识/Tool 维度统计.md>)
- [pkg/authorization 工具授权系统（拦截门 + 审批状态机 + 工具执行融合）](<C-知识/pkg/authorization 工具授权系统（拦截门 + 审批状态机 + 工具执行融合）/pkg/authorization 工具授权系统（拦截门 + 审批状态机 + 工具执行融合）.md>)
- [pkg 基建统一](<C-知识/pkg 基建统一.md>)
- [sync_seed_skill 预置技能同步工具（运行期数据目录增量导入）](<C-知识/sync_seed_skill 预置技能同步工具（运行期数据目录增量导入）/sync_seed_skill 预置技能同步工具（运行期数据目录增量导入）.md>)
- [共享工具凭据增强器](<C-知识/共享工具凭据增强器.md>)
- [共享工具凭据增强器：类型级需求声明 + domain 编排注入 + check 单次实例](<C-知识/共享工具凭据增强器：类型级需求声明 + domain 编排注入 + check 单次实例/共享工具凭据增强器：类型级需求声明 + domain 编排注入 + check 单次实例.md>)
- [内置工具](<C-知识/内置工具.md>)
- [内置工具系统（框架层）](<C-知识/内置工具系统.md>)
- [内置工具集](<C-知识/内置工具集.md>)
- [Shell 执行工具（框架层）](<C-知识/基础设施/工具注册表/Shell 执行工具.md>)
- [工具安全控制](<C-知识/工具安全控制.md>)
- [工具执行引擎](<C-知识/工具执行引擎.md>)
- [工具注册与发现](<C-知识/工具注册与发现.md>)
- [工具注册表（框架层）](<C-知识/工具注册表.md>)
- [工具生态系统](<C-知识/工具生态系统.md>)
- [工具管理 API（业务功能层）](<C-知识/工具管理 API.md>)
- [工具系统三层调用架构：CoreTool trait + Builtin/HTTP/MCP 三协议路由 + register_handler_tool 宏](<C-知识/工具系统三层调用架构：CoreTool trait + Builtin HTTP MCP 三协议路由 + register_handler_tool 宏 + 神经工具免绑定三层校验/工具系统三层调用架构：CoreTool trait + Builtin HTTP MCP 三协议路由 + register_handler_tool 宏 + 神经工具免绑定三层校验.md>)
- [工具详情页配置编辑：HTTP Shell 子表单复用创建页 + MCP 只读 + 内置工具配置表单 id 匹配修复](<C-知识/工具详情页配置编辑：HTTP Shell 子表单复用创建页 + MCP 只读 + 内置工具配置表单 id 匹配修复/工具详情页配置编辑：HTTP Shell 子表单复用创建页 + MCP 只读 + 内置工具配置表单 id 匹配修复.md>)
- [工具输出与安全治理](<C-知识/工具输出与安全治理/工具输出与安全治理.md>)
- [工具输出与安全治理](<C-知识/工具输出与安全治理.md>)
- [技能与工具绑定](<C-知识/技能与工具绑定.md>)
- [技能和工具系统](<C-知识/技能和工具系统.md>)
- [技能系统](<C-知识/技能系统.md>)
- [文件写入工具](<C-知识/文件写入工具.md>)
- [文件系统工具](<C-知识/文件系统工具.md>)
- [文件读取工具](<C-知识/文件读取工具.md>)
- [核心架构与注册机制（框架层）](<C-知识/核心架构与注册机制.md>)
- [HTTP 工具（代码落地层）](<C-知识/核心模块/工具注册表/HTTP 工具.md>)
- [Shell 执行工具（代码落地层）](<C-知识/核心模块/工具注册表/Shell 执行工具.md>)
- [内置工具系统（代码落地层）](<C-知识/核心模块/工具注册表/内置工具系统.md>)
- [工具安全控制](<C-知识/核心模块/工具注册表/工具安全控制.md>)
- [工具注册表（代码落地层）](<C-知识/核心模块/工具注册表/工具注册表.md>)
- [核心架构与注册机制（代码落地层）](<C-知识/核心模块/工具注册表/核心架构与注册机制.md>)
- [用户维度工作区路径改造 + 工具调用安全边界检查（路径逃逸 / 跨用户访问 / 相对路径阻断）](<C-知识/用户维度工作区路径改造 + 工具调用安全边界检查：路径逃逸 跨用户访问 相对路径阻断/用户维度工作区路径改造 + 工具调用安全边界检查：路径逃逸 跨用户访问 相对路径阻断.md>)
- [运行时诊断工具组](<C-知识/运行时诊断工具组.md>)
- [进程列表通过 shell_list LLM 工具双暴露，复用 Agent scope 过滤](<C-知识/进程列表通过 shell_list LLM 工具双暴露，复用 Agent scope 过滤/进程列表通过 shell_list LLM 工具双暴露，复用 Agent scope 过滤.md>)
- [MCP 工具集成（入门概览层）](<C-知识/项目概述/核心功能特性/统一工具调用架构/MCP 工具集成.md>)
