# CC Switch 上游复用台账

上游：farion1231/cc-switch，审核固定版本 e716d8d831e4abe776574b09ad1fe927aa62c2d3。
MIT 许可与版权：third_party/cc-switch/LICENSE。参考源码位于 ~/code/lilyco-relay-references/cc-switch。
目标：最大化复用可移植能力，不移植 Tauri 单用户桌面权限模型。状态必须以源码和测试为依据。

| 上游模块/目录（相对 src-tauri/src/proxy，Web 除外） | 当前状态 | 接入策略 |
|---|---|---|
| usage/parser.rs | 部分源码复用并接入 | 现有 relay-protocol/cc_switch.rs；完善缓存、各协议与估算标记 |
| providers/transform.rs、streaming.rs | 部分源码复用 | 已复用响应解包和结束原因映射；完整转换待移植 |
| providers/responses_late_arguments.rs | 已移植核心及 17 项原测试，HTTP 已接入 | 适配 Relay 已有 SSE framing，保留上游修复；每请求状态隔离，4 MiB 累计工具帧上限，重排后序号连续 |
| providers/transform_codex_chat.rs、streaming_codex_chat.rs | 已移植内核及原测试；HTTP 基础路径已接入 | 管理员显式选择 openai_chat；转换后执行严格 ChatReq 校验，受限 stateless 功能 |
| providers/codex_chat_common.rs、inline_think.rs、claude_reasoning.rs、reasoning_bridge.rs | 前两项已移植；claude_reasoning 的 effort 策略做了保守适配；reasoning_bridge 延后 | Anthropic effort 按预算分桶，并按 OpenAI/DeepSeek/OpenRouter 上游契约映射；未知上游不猜字段；不伪造 Anthropic 签名 |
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

## Codex Chat-only 转换阶段

- 固定 CC Switch 版本不变。新增隔离目录 crates/relay-protocol/src/cc_switch_vendor；移入 transform_codex_chat、streaming_codex_chat、codex_chat_common、codex_chat_tool_history、inline_think、codex_compaction、codex_responses_sse、json_canonical、tool_media、sse 及对应测试。抽取三个独立 transform helper 和原 reasoning 配置 DTO。SHA-256 使用工作区已有 ring，futures 改为已有 futures-util；log、uuid 原已在 Cargo.lock，未升级现有依赖版本。原版模块保持 MIT 来源声明。未引入 Tauri、桌面数据库或系统权限。
- 新增 Relay 专用 CodexChatBridge 边界：管理员在渠道类型选择 openai_chat（或在静态 channel provider 设置该值），即 /v1/responses 经 CC Switch 转换后请求 /chat/completions；其他 provider 仍走原生 Responses。原有渠道未自动切换。路由选定后不对可能已经被上游接收的请求自动重试。静态/动态模型映射先于转换。
- Relay 的现有鉴权、限流/钱包、严格 ChatReq、BillingGuard 和事务结算均保留。原始上游用量先于协议转换采集；缺失真实用量不返回伪造零 usage。流式终止须看到 DONE 与有效 finish_reason，转换状态按请求隔离，累计原始 Chat JSON 帧上限 16 MiB；结算完成后才发送完成事件。上游错误不透传细节。
- 已验证开放的 HTTP 子集：stateless 字符串或消息 input、普通 function 工具及文本工具结果、工具 ID 重放、支持模型的 reasoning.effort、流式与非流式、工具参数分片、异常截断。模型图片输入的转换内核已有原版测试，但真实渠道视觉验收未做。严格 DTO 暂拒绝不能安全表达的字段，如 server-stored previous_response_id/store:true、加密 reasoning history、远程 compaction、内置工具、strict:true、未支持的 request fields。不能将全部已移入的上游内核等同于全部对外能力；未来按明确能力与安全审查放开。
- 上游 transform_codex_chat/tests.rs 中两项依赖未移植 Anthropic converter 的整项跨协议测试暂未导入，名称保存在 transform_codex_chat/deferred-tests.txt；没有改动原测试断言来刷绿。原版保留 261 项测试，本轮新增 Relay 边界 2 项及 HTTP 1 项；协议 289 项、全 workspace 320 项通过（YSM_ENGINE_DIR 指向已恢复的本机引擎），cargo check --workspace --locked 通过。
- 本机未调用真实付费供应商，未修改线上渠道或配置，未部署。后续优先 Codex/Anthropic 双向与 SSE 内核、Gemini 协议、真实 Thinking 与媒体适配、全量 CC Switch 用量/成本和 dev 真机验收。


## Codex CLI compatibility on dev Gemini channels

- Codex CLI 0.172.0 actual request captured using a temporary isolated loopback fixture; no real account configuration or credentials used. Native web search and reasoning summaries disabled in this stateless compatibility profile.
- gemini_openai routes Responses to the existing CC Switch Chat converter. No existing channel provider or model configuration needs rewriting. Native Responses channels remain unchanged.
- Validate bounded client_metadata and prompt_cache_key as local-only hints; never forward them. Accept namespace function tool lists through the vendored converter, reject duplicate identities and unsupported tools. Allow the CLI default optional encrypted-content selector only with no requested reasoning effort and no encrypted history; never synthesize encrypted state. Unknown fields remain rejected.
- Tests: 322 default workspace tests passed; separate ignored real Codex CLI smoke test passed against an isolated mock upstream and test ledger. Real provider quota, multi-turn tool use on dev, and full encrypted reasoning remain unverified.


## Claude reasoning effort adaptation (2026-11-30)

- Source reviewed: CC Switch claude_reasoning.rs and transform.rs::effort_from_thinking at pinned commit e716d8d831e4abe776574b09ad1fe927aa62c2d3 (MIT).
- Adapted into relay-engine/src/reasoning.rs without importing desktop Provider/ProviderMeta, provider OAuth, or local settings state.
- Anthropic effort precedence: explicit output_config.effort, observed top-level reasoning_effort compatibility alias, then thinking mode. Adaptive defaults to xhigh; enabled budgets map below 4,000 to low, 4,000–15,999 to medium, and 16,000+ to high. Explicit thinking disabled suppresses effort.
- Upstream mapping is conservative: OpenAI o-series/GPT-5+/Grok-4.5+ receive allowlisted reasoning_effort; DeepSeek maps to low/high/max; OpenRouter uses reasoning.effort and clamps max to xhigh. Gemini, Kimi, Qwen, GLM, Llama, GPT-4 and unknown OpenAI-compatible routes do not receive guessed reasoning fields.
- This is request-parameter routing only. It does not imply that upstream reasoning output can be represented as a valid Anthropic signed thinking block. AnthropicStream continues to reject unsigned reasoning output. reasoning_bridge.rs uses a CC Switch opaque carrier in the Anthropic signature slot and is deferred until Relay implements an explicit Responses ↔ Anthropic stateless history bridge with a documented compatibility contract.
- Regression coverage: Anthropic budget tiers/disabled behavior; upstream field omission, DeepSeek/OpenRouter mappings, OpenAI family allowlist and max clamping; existing Claude tool-roundtrip and Anthropic SSE HTTP tests.
