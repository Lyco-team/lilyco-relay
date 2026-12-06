# Claude Code 协议兼容第一阶段

日期：2026-11-29。目标：恢复 CC Switch 的 OpenAI Chat 路径，并为 Anthropic Messages/Codex 建立独立协议边界。遵循 AGENTS.md 与 lyco_dev；不改线上配置、渠道凭据或钱包隔离策略。

## Goal / Design & Why

- 新增 relay-protocol workspace crate；复用已有 serde、serde_json，保持外部 DTO 白名单。未引入外部第三方库；Awesome Rust 候选及许可证门禁见 AGENTS.md。
- Anthropic 非流式 Messages 将 system、tools、tool_choice、tool_use、tool_result、reasoning_effort/output_config.effort 转换为 ChatReq；OpenAI 路径支持 tools/tool_calls、assistant 的 null content、stream_options 和 reasoning_effort。上游工具调用 JSON 先验证再进入非流式结算；prompt 估算包含工具 schema 和历史调用参数。
- OpenAI SSE 继续复用 reqwest/eventsource-stream/async-stream。即使客户端不请求 usage，也向上游请求 usage 用于结算；客户端显式 false 时隐藏 usage-only chunk 和 usage 字段。工具参数及 reasoning_content 纳入缺失 usage 时的估算。上游明确 DONE 且结算成功后才发送 DONE；截断则发脱敏 error。
- 修复账本秒级 hold_id 冲突：使用既有 ring SystemRandom 生成 128-bit 随机标识，生成失败在预扣前返回结构化错误。保留现有结算逻辑，不声称已解决账本事务原子性或跨进程恢复。

## 验收矩阵（本机 mock / 内存账本）

- 已通过：Anthropic 请求解析、工具历史、effort 映射、未知字段与非法工具输入拒绝。
- 已通过：OpenAI 工具历史 null content、参数估算、stream_options 白名单。
- 已通过：HTTP 两轮 Anthropic 工具调用 ID/参数/工具结果/钱包变更；拒绝注入字段。
- 已通过：OpenAI SSE 工具分片、usage 显示/隐藏、正常结束与异常截断、连续请求流水计数。
- 已通过：Anthropic Messages SSE 事件状态机、并行工具索引归并、工具参数增量与 usage 结算；签名 thinking 输出仍不做伪造转换。待完成：context_management 等尚未支持字段；cache_control、metadata 仅接受或降级，不保证上游语义等价；严格工具 schema 的完整保证。
- 待完成：进程崩溃后的持久化 hold 恢复、全局并发额度预留、真实上游模型能力识别、Responses ↔ Anthropic 无状态历史桥接、Codex/Claude Code 真机验收及 dev 部署验证。没有部署生产。

## 构建验证与已知障碍

- cargo check --workspace --locked 通过。
- cargo clippy --workspace --all-targets --locked 通过（存在既有警告）。
- cargo fmt --all -- --check 未通过：仓库存在既有格式差异；仅格式化新 crate，不混入全仓格式化变更。
- 历史障碍（2026-11-29）：全 workspace 测试曾因未设置 YSM_ENGINE_DIR 返回 HTTP 502；2026-11-30 已通过设置到已安装的 ysm-web/engine 并加入 scripts/test-workspace.sh 解决，当前完整测试通过。
- 测试仅用本地 mock 和内存数据库，没有使用真实额度、真实凭据或线上账本。

## 回滚与分支

开发分支 fix/claude-code-compat 从本地 dev 分支切出。远端当前指向 lilyco-safe.git，未确认远端用途前不 push；本机未跟踪的 deploy/moss/ 保留。上线前单独确认远端、部署环境、数据备份及回滚；当前变更可按本地 Git 提交逐个 revert。


## 第二、三阶段本机验收

- CC Switch 参考版本 e716d8d831e4abe776574b09ad1fe927aa62c2d3（MIT），源码及 LICENSE 见 AGENTS.md / third_party/cc-switch。复用 Chat envelope 解包、用量与缓存字段识别、Gemini 数值解析、结束原因映射和 Web 数值格式化。未引入 Tauri 或桌面端数据库。
- Anthropic Messages 基础 SSE、并行工具索引归并及 OpenAI SSE 共享 BillingGuard；已测正常结束、客户端断连、异常截断、重复结算/退款。工具参数先缓冲验证再输出；不是完全原生 Anthropic passthrough。签名 Thinking 及其历史尚不支持，不能伪造签名。
- 账本结算以独立 Turso 事务和唯一流水 ID 保证一次结算；修复预扣 UPDATE 无命中仍返回成功的问题。进程崩溃后的持久化 hold 恢复、全局并发额度预留仍待完成。
- 原生 Responses SSE 转发支持 response.created、delta、completed / incomplete，保留上游事件名；异常截断不伪造成功终止，复用断连结算与 CC Switch 用量解析。适用于真正支持 Responses 的渠道。DB 渠道与静态配置均可选择；暂不对可能已受理的请求自动重试。Chat-only 渠道的 Responses 双向转换、工具/Thinking 历史与真实 Codex 验收仍待完成。
- Web 按最近个人调用记录聚合模型用量，切换 tokens、请求数、积分，图表最多展示十个模型，明确不是全量历史；保留 CC Switch 数值格式化和许可证。缓存命中率、供应商维度、首字延迟和速度需要后端真实数据，不以缺失字段虚构。
- YSM: 原 editable 安装指向已删除的 /tmp 目录；按 engine/requirements.txt 固定 commit 重新安装至原 .venv 后，generate.py 示例生成 ZIP 成功（8 个文件）。
- 历史第二、三阶段验收（2026-11-29）：cargo check、设置 YSM_ENGINE_DIR 的 workspace 测试（当时 36 项）、pnpm build、git diff --check 通过。2026-11-30 的当前完整测试结果见下方验证更新。Web 构建仍有既有大 chunk 警告；全仓 fmt 基线差异未整体格式化。
- 历史记录（2026-11-30 部署前）：dev SSH 与只读健康检查通过；旧部署脚本会覆盖远端 models.toml（dev 当前 469 个模型），后续仅在明确核对并保留线上配置、备份与回滚的前提下部署。未调用付费上游、未 push。

## Claude Code 2.1.332 tool description compatibility

Actual CC Switch request log returned invalid_input: tool description exceeds 8000 chars. Raise the per-tool UTF-8 byte budget to 64 KiB and bound aggregate descriptions to 512 KiB. No tool description truncation, no relaxation of unknown-field rejection or authentication. Regression covers accepted long descriptions and both hard limits.


## 2026-11-30 verification update

- Re-ran cargo check --workspace --locked: passed.
- Re-ran cargo test --workspace --locked: passed when YSM_ENGINE_DIR=/home/lilyco/code/ysm-web/engine points at the installed, pinned YSM worker. The earlier 502 was an environment-path failure (./ysm-engine was not present in the test working directory), not a Claude protocol regression.
- Added scripts/test-workspace.sh to auto-discover the sibling ../ysm-web/engine, validate its .venv/bin/python and generate.py, and run the complete locked workspace suite. It fails early with setup guidance if the worker is missing rather than silently skipping YSM coverage.
- cargo clippy --workspace --all-targets --locked passes with existing warnings in the vendored CC Switch protocol code; warnings are not promoted to errors.
- pnpm --dir web build passes; existing large-chunk and upstream PURE-annotation warnings remain non-fatal.
- cargo fmt --all -- --check still reports broad pre-existing formatting differences across the workspace. No repository-wide formatting sweep was applied, to avoid mixing unrelated changes into protocol work.
- The untracked deploy/moss/ directory was left untouched. No production deployment, live provider call, credential change, or push was performed.


## Claude Code reasoning effort routing (2026-11-30)

- Anthropic request conversion now preserves explicit output_config.effort, accepts the observed top-level reasoning_effort alias, maps thinking.adaptive to xhigh, and buckets thinking.enabled budgets (<4k low, 4k–15,999 medium, >=16k high). Explicit thinking.disabled suppresses effort.
- Upstream parameters are route-aware rather than blindly forwarded: OpenAI o-series/GPT-5+/Grok-4.5+ use allowlisted reasoning_effort; DeepSeek uses low/high/max tiers; OpenRouter uses reasoning.effort (max clamps to xhigh). Gemini, Kimi, Qwen, GLM, Llama, GPT-4 and unknown routes omit the field to avoid unsupported-parameter 400/422 responses.
- No vendor signature is fabricated. Unsigned reasoning_content from Chat Completions remains rejected for Anthropic SSE; CC Switch's reasoning_bridge opaque carrier is deferred until a full Responses ↔ Anthropic history bridge exists.
- Added route-level regression tests and preserved the existing Claude two-turn tool billing, Anthropic SSE tool blocks, and OpenAI SSE usage/truncation tests.


## 2026-11-30 dev deployment and Claude Code live smoke

- Deployed the fix/claude-code-compat build for commit 4e04d03 to the dev server only. Binary SHA-256: 68c30919a2521ae3ac876626cc3eb2f91b40ae2a23b6d5475bf5e633591d1c89. Previous binary backup: /opt/lilyco-relay/backups/lilyco-relay.pre-4e04d03.20261130-151059.
- Deployment was binary-only. Remote models.toml SHA-256 remained f42aa2b0d900f19fb68e63f8b89b1171a17f8b1d95413273d912f2adb042cea1; gateway.toml remained bf12edc6ea245d970cc2766a09d0e81311c5a16f035ba5d0a65ea44ecb5791ee. No database or channel credentials were changed.
- Correct Claude Code API base URL is https://dev.lain42.top/relay; public /v1/* without /relay falls back to the frontend. /relay/v1/models and /relay/api/v1/health are the actual JSON API routes.
- The server performs non-blocking dynamic model sync at startup. Immediately after restart health can briefly report only the 53 static models; after the background sync completed, it returned to 469. Wait for model sync before treating the count as final.
- Local Claude Code 2.1.332 normally connects through the user's CC Switch proxy at 127.0.0.1:15721. For a controlled run, set a temporary CLAUDE_CONFIG_DIR; a local Anthropic mock then confirmed POST /v1/messages?beta=true, stream=true, three advertised tools, and the presence of x-api-key and anthropic-version. The CLI successfully consumed the mock Anthropic SSE response.
- A second local mock forced an Anthropic Read tool_use SSE block. Claude Code executed Read in an isolated temporary working directory, then sent a second Messages request containing one tool_result and consumed the final response. This verifies the actual CLI tool loop against an Anthropic mock; Relay-side tool mapping and billing remain covered by the Rust HTTP tests.
- With CLI --effort high, the captured Anthropic request contained thinking.type=adaptive and output_config.effort=high (no top-level reasoning_effort). The Relay adapter's explicit output_config.effort precedence therefore matches the real client's request shape. The model-unrecognized warning is expected for a custom gateway model ID; the request was still sent to the mock.

- A direct dev request with an invalid API key returned HTTP 401, confirming that the dev route enforces Relay authentication. No authenticated model request was made to dev and no paid upstream was called.
- Added scripts/claude-code-dev-smoke.sh. It isolates Claude Code configuration, verifies that the selected model is advertised with allow_free=true and zero input/output rates, then runs one real CLI request. To complete the authenticated dev test, create a temporary API key restricted to free:gemma-4-31b with a small quota and short expiry, set ANTHROPIC_API_KEY in the local shell, and run ./scripts/claude-code-dev-smoke.sh. Do not paste the key into chat; revoke it after the test.
- Production was not deployed. No push, top-up, real paid usage, user-key change, or modification to the untracked deploy/moss/ directory occurred.

## Structured-output compatibility (2026-11-30)

Goal: preserve the caller-provided JSON Schema rather than reject Anthropic
output_config.format or rely on prompt-only formatting.

Design: map Anthropic json_schema to the typed Chat Completions
response_format.json_schema contract with strict=true; preserve effort independently.
Bound schema size to 64 KiB, reject unsupported format kinds/non-object schemas,
and account for schema bytes in prompt-token estimation. The existing upstream
serialization, authentication, routing, and billing pipeline remains in use.
No evaluator verdict is generated or repaired by the relay.

Verification: protocol regression and isolated Gemini-compatible HTTP upstream
fixture confirm exact schema forwarding, JSON text round-trip and one ledger
settlement. Workspace check, tests (331 passed, one ignored with YSM_ENGINE_DIR),
and clippy passed; repository-wide rustfmt has existing baseline differences.
Actual CC Switch schema forwarding, streaming structured output, and live Goal
completion remain unverified. Upstream providers may reject unsupported schemas;
no claim is made that every provider enforces them. No production deployment.
Rollback: revert this change on the development branch.

## Integrated dev verification (2026-11-30)

- Integrated remote main CI fixes, Claude compatibility and the CC Switch full-port
  branch on local dev. Resolved overlapping stream construction by retaining
  typed chat_payload (including reasoning/response format) and scoped Gemini
  signature replay. Preserved both sets of regression tests.
- Added Anthropic SSE structured-output regression: the mock upstream asserts
  exact JSON Schema forwarding; split text chunks reassemble to valid JSON,
  message_stop is emitted once, and the test ledger settles once.
- Workspace check and tests: 780 passed, 1 ignored. The free-alias payment-error
  regression is explicitly included. Web build and clippy exit successfully
  (warnings remain); git diff --check passes.
- Live CC Switch Goal evaluator, actual provider schema enforcement, and native
  Gemini/Responses structured-output support remain unverified or unsupported.
  Local integration only: no production changes, no live billing, no push.
