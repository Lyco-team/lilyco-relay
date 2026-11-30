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
| providers/codex_chat_common.rs、inline_think.rs、claude_reasoning.rs、reasoning_bridge.rs | common、inline_think、reasoning_bridge 已移植；claude_reasoning effort 策略已保守适配 | Thinking 内核已具备部分能力，公开边界仍拒绝未验证签名与历史重放 |
| providers/codex_chat_history.rs、codex_chat_tool_history.rs、codex_compaction.rs | 后两项已移植内核，历史持久化待移植 | 先解决租户、会话和历史存储隔离 |
| providers/codex_responses_arguments.rs、codex_responses_sse.rs | SSE 内核已移植；arguments 待评估 | 审核重复 JSON 键策略、流式状态机 |
| providers/transform_codex_anthropic.rs、streaming_codex_anthropic.rs、transform_responses.rs、streaming_responses.rs | 四个内核及原版测试已移植；双向 stateless HTTP 已接入 | anthropic_native 与 openai_responses 显式渠道；签名 Thinking 和真实渠道验收待完成 |
| providers/transform_gemini.rs、streaming_gemini.rs、gemini_schema.rs、gemini_shadow.rs | 四个内核及原测试已移植；Claude/Codex → Gemini 原生 HTTP 已接入 | 显式 gemini_native 渠道；签名缓存及真实渠道验收仍待完成 |
| providers/transform_codex_chat_gemini_schema.rs、transform_codex_chat_moonshot_schema.rs、transform_codex_responses_* | 待移植 | 按厂商问题及原测试逐项评估 |
| sse.rs、content_encoding.rs、json_canonical.rs、error_mapper.rs、media_sanitizer.rs、tool_media.rs | SSE、canonical、tool_media 已移植；其余待评估 | 优先独立纯模块；保留已有成熟依赖及严格校验 |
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

## Codex / Anthropic conversion core, stage 1

- Dedicated worktree: ~/code/lilyco-relay-cc-port, feat/cc-switch-full-port, based on 653b0f0. Original worktree and untracked deploy/moss/ preserved.
- Vendored transform_codex_anthropic.rs and streaming_codex_anthropic.rs at the pinned CC Switch revision; retained upstream tests. Extracted model-capability helpers from thinking_optimizer.rs and tool input sanitizers from transform_responses.rs. Adapted imports and the local error enum, without a Tauri runtime.
- Restored the two deferred cross-protocol namespace regression tests, both passed. Protocol suite: 393 passed. Full reverse converter and HTTP routing remain separate tasks. No native signature or encrypted-state replay is enabled at the public Relay boundary merely by importing these pure modules.

## Codex / Anthropic conversion core, stage 2

- Imported complete CC Switch transform_responses.rs, streaming_responses.rs, reasoning_bridge.rs and their original test modules. Replaced the stage-1 sanitizer-only extraction with the complete reverse converter. Copied the pure attribution-header, reasoning effort and schema helpers from transform.rs; adjusted crate paths and futures imports only. No new dependencies.
- Protocol suite: 623 tests passed (230 more than stage 1), including both directions of conversion, tool replay, SSE, reasoning and cache usage mapping.
- Server-side routing, per-tenant scope, strict stateless wire validation and actual native provider billing must be checked before public enablement. The vendored reasoning bridge can encode replay data, not generate a real vendor signature; do not claim native encrypted-thinking support. No changes to production or dev deployment in this stage.

## Native Anthropic Responses HTTP path

- Explicit anthropic_native provider now maps /v1/responses to /messages using the vendored CC Switch converter and Anthropic API authentication headers. Existing OpenAI/Gemini and native Responses paths remain unchanged. Request model mapping and authorization/wallet policy precede conversion. Both JSON and SSE use the existing single-receipt BillingGuard.
- Stateless input/namespace/tools validation remains strict. Unsupported reasoning effort, encrypted replay, hosted tools and unknown fields rejected; adaptive models requiring thinking cannot enter this limited mode. Output accepts text and function calls, validates tool arguments, rejects unknown block types, repeated indices and mismatched deltas. Requires message_delta with known stop reason and message_stop; truncated output does not emit a completed event. Conversion cap 16 MiB.
- Native Anthropic input is fresh input plus cache read/write; raw cumulative usage snapshots are merged across message_start/message_delta before ledger settlement. Incomplete output without final usage is conservatively estimated; no fabricated provider cost. Cache counts stored separately, not double-counted in inclusive input. Existing pricing policy still charges inclusive input at the configured rate; separate cache rates remain pending.
- Mock HTTP test covers native authentication header shape, model mapping, JSON/SSE tool calls, cache read/write, wallet debit and truncation. Reverse Anthropic client → Responses upstream route, full signed Thinking, real provider calls and dev rollout remain pending. No new dependencies.

## Claude Messages → Responses-only HTTP path

- Added an explicit openai_responses provider option in the admin channel selector. /v1/messages requests on a dedicated Responses-only pool use CC Switch transform_responses and streaming_responses; mixed protocol pools are rejected on this path instead of guessing. Existing Chat/Gemini routes are unchanged. Per-channel mapping, health/cooldown, quota, authorization, key scope/IP/risk checks, prehold and idempotent BillingGuard remain in force. No retry after possible acceptance.
- Strict typed Anthropic request validation before conversion; the public stateless subset permits text, validated image input and ordinary function tools/text results. Reject unsupported strict:true, top_k, stop_sequences, active Thinking, signed/redacted history, output_config, reasoning_effort and max_tokens below the upstream minimum 16. Existing cache_control hints and metadata are not forwarded across provider boundaries. Explicit store:false, no shared cache identity; tool replay counts checked. No synthetic vendor signatures or hosted tools enabled.
- Native Responses JSON and SSE conversion shares CC Switch state machine, late argument repair and raw usage accounting. Anthropic-facing fresh input excludes the reported cache read/write subsets; ledger bills inclusive source usage only once, with cache metrics separately stored. Require a terminal response and settle before message_delta/message_stop; errors/truncation use sanitized error frames. Missing final usage stays unreported and uses the established fallback, rather than a fabricated final count. Conversion budget 16 MiB.
- Mock HTTP regression covers two-turn tool replay, upstream model and stateless settings, stream argument fragments, cache read/write, wallet settlement, truncation, unsupported field rejection/refund and missing credentials. Full signed Thinking, real upstream/client verification, separate cache price rates and deployment remain pending. No new dependencies.

- 本轮验收：627 项协议测试、661 项默认 workspace 测试通过；1 项可选 Codex CLI 测试未重跑。cargo check 与 clippy 通过（存在警告）；Web TypeScript/Vite 构建通过，保留既有大 chunk 警告。回滚方式：独立分支 revert 本阶段提交即可，dev 未部署。

## Gemini native conversion core

- Imported CC Switch transform_gemini.rs (including its tests submodule), streaming_gemini.rs, gemini_schema.rs and gemini_shadow.rs at e716d8d831e4abe776574b09ad1fe927aa62c2d3. Preserved MIT attribution. Reused existing Tokio test runtime in place of futures executor, corrected module imports and included the upstream make_default_adaptive_thinking_explicit helper. No new dependencies.
- 87 additional upstream tests pass, covering function schemas, parallel calls with absent/empty IDs, tool result replay, cache accounting, thought-signature retention, media conversion, stream snapshots and thinking controls. 714 protocol tests pass.
- These are isolated pure conversion modules, not an enabled native Gemini HTTP route. The desktop shadow cache uses provider/session keys only; do not enable it in Relay without tenant/API-key/channel provenance, bounded memory, isolation and expiry tests. The upstream skip-thought-signature placeholder must not be used to bypass validation in Relay. Gemini SSE core emits closing events on EOF; add a verified finish reason and sanitized error boundary before routing real requests. Preserve raw usage snapshots and billing, and reject unsupported state/media instead of silently discarding it. Existing gemini_openai routes unchanged.

- Full workspace: 748 default tests passed, 1 optional Codex CLI test ignored. No Web changes or dev rollout.

## Gemini native HTTP: Claude stateless path

- Admin provider gemini_native explicitly routes /v1/messages to Gemini generateContent or streamGenerateContent?alt=sse; reuse existing native URL/model normalization, x-goog-api-key, per-channel quota, mapping, cooldown and shared prehold/BillingGuard. No retry after possibly accepted request. Mixed protocol pools rejected on this path; gemini_openai unchanged. No new dependencies.
- Reuse CC Switch schema hints, stateless request/JSON/SSE converters. Keep strict typed Anthropic request validation, tool/result counts and bounded model path. Reject active Thinking, signed history, strict tools, unsupported parallel-tool disabling, unsupported explicit thinking-off, top_k/output_config/effort and generated skip signature placeholder; no shadow cache enabled. Default model reasoning may be internal; do not expose hidden thought or claim genuine signatures. Image conversion exists but no live image verification. Full Codex → native Gemini remains pending.
- Require supported upstream finish reason or explicit safety block, reject unsupported candidate/part shape and post-terminal candidate content, 16 MiB cumulative SSE data budget. Upstream CC Switch converter borrows raw source, allowing source usage observation before conversion and cancellation-safe guard ownership. Settle before message_delta/message_stop; truncated stream emits sanitized error. Raw Gemini cumulative usage fields are merged, not summed, including trailing usage-only events and numeric string counts. Client fresh input = inclusive prompt minus cache hit; output = total minus prompt, including thinking. Unknown usage is null, estimated fallback tracked by ledger. The estimated text/tool size heuristic is not an exact tokenizer. Tools remain buffered until end (upstream ordering behavior).
- Mock HTTP regression covers native path/header, synthesized tool ID replay, JSON/SSE, split usage, cache, wallet and truncation. No live provider request, no deployment. Rollback: revert the stage commit on isolated worktree.

- Verification: 716 protocol tests and 751 default workspace tests passed; one optional Codex CLI smoke test ignored. Cargo check and clippy passed (warnings remain); TypeScript/Vite build passed (large bundle warnings remain).

## Gemini native HTTP: Codex stateless path

- /v1/responses now supports explicit gemini_native channels using the pinned CC Switch Responses → Anthropic → Gemini request converter chain and the inverse response chain. Reuse the existing native Gemini HTTP sender, mapped model, x-goog-api-key and channel quota/cooldown policy. Both bridges are attached only to the individual upstream response; namespace identity survives both conversions without process-global state.
- Shared Gemini streaming path performs raw usage observation, bounded data processing, terminal verification and settlement exactly once; Anthropic lifecycle events feed the existing strict Responses state machine. Adapt tool block initial input to an empty object before the subsequent argument delta. Terminal Responses completion/incompletion is emitted only after settlement. Invalid or truncated SSE produces a sanitized protocol-specific error. No retry after possible acceptance. JSON and SSE preserve raw inclusive input, cache hits and output usage; no second charge on intermediate Anthropic usage. Existing Claude Gemini path retains its own event format.
- Mock HTTP covers namespace tool flattening/unflattening, synthesized tool IDs, two-turn result replay, native request path/authentication, split usage snapshots/trailing cache usage, single wallet charge, truncation, unsupported reasoning refund and missing credentials. The current stateless adapter is not a direct independent Gemini Responses protocol, and composed converters retain their existing restrictions: active Thinking, signed history, strict tools, unsupported parallel-disable semantics, hosted tools and signature placeholders are rejected. Tools are buffered until end. Gemini 3+ tool history requiring real signatures remains unavailable until tenant-bound provenance; no real provider or multimodal verification in this change.
- No dependency or Web changes. No dev deployment. Rollback: revert the stage commit on isolated worktree.

- Verification: 716 protocol tests and 752 default workspace tests passed; one optional Codex CLI smoke test ignored. Cargo check passed.

## Gemini signature provenance boundary (internal JSON adapter)

- Introduced Relay-owned GeminiSignatureStore; reused CC Switch canonical JSON and synthesized tool ID conventions. Do not directly expose desktop GeminiShadowStore across users. Scope is a length-prefixed SHA-256 digest of authenticated owner/key ID, actual upstream channel/model/endpoint/credential revision and a bounded session identifier. Trusted caller must supply authenticated values; client metadata alone is not trusted. No raw credentials, prompts or tool arguments retained; bounded in-memory signature bytes and entry count, monotonic TTL, no expiry refresh on read or duplicate observation. Fail closed on full/poisoned store, conflicting ID, signature alias, placeholder or missing evidence.
- Internal ClaudeGeminiBridge prepare_scoped / finish_json_scoped methods pair actual upstream signed functionCall parts with exactly emitted tool_use blocks (including synthetic ID, name and canonical arguments). Restore only an exact scoped match in place of the desktop-generated placeholder before returning the converted request. Existing public stateless path still rejects any generated signature placeholder; inspection now targets structural signature fields instead of arbitrary prompt substrings. No vendor signature synthesis or verification claim: provenance records observed upstream bytes, and vendor verification remains the upstream's responsibility.
- Tests cover tenant/key/session/channel/model/endpoint/credential-revision boundaries, conflicting signatures, altered arguments, capacity/expiry and an end-to-end converter JSON signature fixture. Not yet enabled on HTTP routes: authenticated scope propagation, credential rotation epoch, conversation ownership, configuration limits, full transcript integrity, stream capture, multi-instance policy and real Gemini 3+ acceptance remain pending. Only tool signatures supported in this internal API, not text/thought signatures or Anthropic encrypted thinking history. No real vendor signature in test fixtures. No dependency or Web changes, no deploy.

- Verification: 721 protocol tests and 757 default workspace tests passed, 1 optional CLI test ignored.

## Gemini Chat SSE empty completion diagnostics

- Live Claude Code via CC Switch emitted message_start, message_delta(end_turn), message_stop, with zero content blocks and zero tool calls, twice. The public client falsely reported success. The raw upstream shape was not yet known.
- Added GeminiChatShape to the gemini_openai Chat stream path, sharing CC Switch chat_content_segments. Only counters and an allowlisted finish reason are retained/logged; no prompts, arguments, raw payload, or credentials. Logs identify empty normal stop, absent delta, missing tool indices, non-string arguments, duplicate reasoning aliases and visible text/thinking/tool/refusal counts. Do not infer the vendor root cause before observing the live shape.
- Suppress an empty normal-stop terminal frame and the successful DONE marker. Still consume trailing raw usage and settle once, with failed outcome and sanitized error. Explicit filter/length results are not treated as empty normal stops. No retries or synthetic text; other providers unchanged. Tests include shape-only diagnostics and HTTP error/usage/wallet regression. This does not yet repair missing tool calls.
- Verification: 724 protocol tests, 762 default workspace tests passed; one optional Codex CLI smoke test ignored. No Web or dependency change.

## Gemini tool SSE compatibility repair

- Live diagnosis (two actual Claude Code turns): each raw Gemini Chat stream had two chunks, zero text/thinking chunks, one tool call with missing index, and finish reason stop. CC Switch discarded the tool chunk because its Chat SSE DTO requires an integer index, then emitted an empty Anthropic end_turn. This is distinct from the earlier tool-description byte-budget error.
- Add request-local GeminiChatRepair only for the explicit gemini_openai Chat SSE provider. Stable upstream call IDs identify missing-index fragments; reserve explicit indices, allocate distinct bounded indices for different IDs, reject ambiguous anonymous parallel continuations or malformed calls. Retain original call IDs and arguments, no synthetic tool IDs or signatures. Validate complete tool calls and rewrite normal stop to tool_calls only after validation; ordinary text stop remains unchanged. Raw usage observation precedes repair; billing retains a single settlement. Both OpenAI Chat and direct Anthropic adapters share this fix. Other provider paths unchanged.
- Tests cover missing-index parallel fragments, conflicting/ambiguous calls, malformed DTOs/arguments, normal text, and HTTP Chat/Anthropic event conversion and settlement. Real Claude Code acceptance is separate from these mock tests.

## Free alias routing hotfix

- Live CC Switch 502 details identify the final fallback as openrouter-pool-1 HTTP 402. Offline backup metadata confirms gemini-aistudio-free is the enabled owner and OpenRouter is a wildcard candidate with no explicit alias mapping. The original Gemini failure remains to be measured after this change.
- Free catalog aliases with an owner are pinned to their owning channel in DB candidate selection. The Chat router independently enforces the boundary and does not retry the same owner through TOML when an enabled DB credential was selected (or the DB channel is cooled/quota-limited). Other paid aliases retain the existing wildcard policy. No model price, credentials, or channel configuration changed. This conservative rule intentionally disables cross-channel failover for free aliases until an explicit verified free-route policy exists.
- Chat stream and nonstream upstream HTTP 401/402/403 join the existing short cooldown for 429 and server failures. No retries on a free alias's failed DB owner, no synthetic usage or data. This does not create free quota or repair upstream availability. Rollback: revert this commit; no database migration.

## Authenticated Gemini Chat tool signature replay

- Live first-turn Read execution succeeded; Gemini rejected the second Chat request with HTTP 400. CC Switch documents Gemini Chat's extra_content.google.thought_signature; strict Relay Chat DTO and desktop conversion do not preserve it on replay. This repair captures only actual upstream tool-call signatures, not client-provided values or dummy signatures.
- Reuse GeminiSignatureStore and existing CC Switch-compatible indexed tool repair. Attach a scoped replay capability to the selected upstream response after the authenticated ledger hold; bind to owner, key, effective channel/model/endpoint, credential fingerprint, alias and exact call ID/name/canonical arguments. No raw credentials, tool arguments or prompts retained in cache. Bounded process-local store (2h TTL, 8192 entries, 32 MiB signatures, 64 KiB per signature); no sliding expiry. Record only validated tool completion after DONE; recover known signatures before upstream request. Unknown/expired signatures remain absent for upstream validation, known altered arguments fail closed. Existing public strict DTO is unchanged. Scope is per authenticated key and call identity, not a full conversation transcript; restart/multi-instance and non-streaming/Responses/other protocol paths are not yet covered.
- Tests: canonical argument order, cross-owner no recovery, tampered arguments rejected, authenticated two-turn Chat HTTP mock verifies original signature on upstream tool history and one settlement per successful call, rejected tamper refunds. 729 protocol / 771 default workspace tests passed, one optional CLI ignored, cargo check passed. Real upstream verification remains separate. No new dependency, config or Web changes; revert commit for rollback.
