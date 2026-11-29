# CC Switch 上游复用台账

上游：farion1231/cc-switch，审核固定版本 e716d8d831e4abe776574b09ad1fe927aa62c2d3。
MIT 许可与版权：third_party/cc-switch/LICENSE。参考源码位于 ~/code/lilyco-relay-references/cc-switch。
目标：最大化复用可移植能力，不移植 Tauri 单用户桌面权限模型。状态必须以源码和测试为依据。

| 上游模块/目录（相对 src-tauri/src/proxy，Web 除外） | 当前状态 | 接入策略 |
|---|---|---|
| usage/parser.rs | 部分源码复用并接入 | 现有 relay-protocol/cc_switch.rs；完善缓存、各协议与估算标记 |
| providers/transform.rs、streaming.rs | 部分源码复用 | 已复用响应解包和结束原因映射；完整转换待移植 |
| providers/responses_late_arguments.rs | 已移植核心及 17 项原测试，HTTP 已接入 | 适配 Relay 已有 SSE framing，保留上游修复；每请求状态隔离，4 MiB 累计工具帧上限，重排后序号连续 |
| providers/transform_codex_chat.rs、streaming_codex_chat.rs | 待移植 | 明确渠道 API 协议配置；保留严格 DTO、工具权限和计费边界 |
| providers/codex_chat_common.rs、inline_think.rs、claude_reasoning.rs、reasoning_bridge.rs | 待移植 | 提取纯逻辑和测试；不可把模拟 signature 误当真实厂商签名 |
| providers/codex_chat_history.rs、codex_chat_tool_history.rs、codex_compaction.rs | 待移植 | 先解决租户、会话和历史存储隔离 |
| providers/codex_responses_arguments.rs、codex_responses_sse.rs | 待移植 | 分别审核重复 JSON 键策略、流式状态机 |
| providers/transform_codex_anthropic.rs、streaming_codex_anthropic.rs、transform_responses.rs、streaming_responses.rs | 待移植 | 建立完整协议矩阵，区分原生及转换模式 |
| providers/transform_gemini.rs、streaming_gemini.rs、gemini_schema.rs、gemini_shadow.rs | 待移植 | 校验媒体大小、工具 Schema、Thought Signature、上游真实能力 |
| providers/transform_codex_chat_gemini_schema.rs、transform_codex_chat_moonshot_schema.rs、transform_codex_responses_* | 待移植 | 按厂商问题及原测试逐项评估 |
| sse.rs、content_encoding.rs、json_canonical.rs、error_mapper.rs、media_sanitizer.rs、tool_media.rs | 待评估 | 优先独立纯模块；保留已有成熟依赖及严格校验 |
| usage/calculator.rs、usage/logger.rs、handler_config.rs | 部分等价、待复用 | 保留独立多租户账本；上游真实成本与销售价格区分 |
| circuit_breaker.rs、failover_switch.rs、provider_router.rs、upstream_pool.rs、model_mapper.rs | Relay 已有基础功能 | 对照上游改进容错、渠道映射、禁止不安全重试 |
| body_filter.rs、upstream_guard.rs、browser_guard.rs、classifier_guard.rs、privacy_filter/ | 待评估 | 零信任审查；不记录敏感 prompt、凭据、工具参数 |
| provider auth、OAuth、quota、copilot、codex、gemini 等 | 待评估 | 服务端每账户授权、租户隔离、官方使用条件、凭据保护 |
| Web src/components/usage | 部分复用及适配 | 数字格式化源码已引入，用量中心已适配；完整组件、成本、诊断仍需完善 |
| Web src/components/providers、proxy、quota、profiles、universal | 待评估 | 复用组件与设计，使用 Relay API |
| Web MCP、Skills、Prompts、Sessions、Workspace、Deep Link、Settings、i18n | 待评估 | 逐项移植服务端适用功能，权限与配置严格隔离 |
| 系统托盘、Tauri IPC、桌面系统代理、全局配置写入 | 不直接移植 | 属于客户端系统边界；如需远程管理，应独立授权和审计 |

## 本轮验收

- 上游 late_arguments 修复核心直接复用，原 17 项测试全部保留并通过；额外覆盖请求隔离和 4 MiB 上限。
- HTTP mock 回归验证迟到参数、工具名与 call_id 恢复、序号、上游 cost 脱敏及单次账本结算。
- Cargo workspace check 与全工作区测试通过，YSM_ENGINE_DIR 使用本机已恢复环境。56 项测试通过。
- bytes 仅为原测试的 dev-dependency，已经是 workspace 依赖，无新增运行时第三方依赖。
- 未部署、未调用付费上游、未推送。真实 MiniMax/MiMo 渠道及 Codex 仍待验收。
- 当前修复保留上游行为：缺乏证据的字段不猜测，不声称能修复所有损坏或未完成的工具调用。流式错误和进程崩溃恢复仍沿用当前边界。

## 维护流程

对每个上游文件，记录版本、许可、改动、适用渠道、原测试迁移及端到端测试。每次升级通过可审计的提交增量更新，不覆盖 Relay 鉴权或账本。禁止将未移植或只参考的模块标为完成。
