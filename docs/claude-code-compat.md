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
- 待完成：独立 Anthropic SSE 事件状态机（当前 Messages 仍非流式）；并行工具调用与签名 thinking 的完整转换；context_management 等尚未支持字段；cache_control、metadata 等仅接受或降级，不保证上游语义等价；严格工具 schema 的保证仍待补齐。
- 待完成：客户端主动断连的异步结算 guard、原子幂等账本与断电恢复；真实上游模型能力识别、Codex Responses、Claude Code 真机及 dev 部署验证。没有部署生产。

## 构建验证与已知障碍

- cargo check --workspace --locked 通过。
- cargo clippy --workspace --all-targets --locked 通过（存在既有警告）。
- cargo fmt --all -- --check 未通过：仓库存在既有格式差异；仅格式化新 crate，不混入全仓格式化变更。
- 全 workspace 测试：YSM 集成测试仍失败（HTTP 502）。本机独立运行 ysm-web/engine/generate.py 已复现 ModuleNotFoundError: ysm_engine；需要单独恢复其已固定版本的 Python 环境和 YSM_ENGINE_DIR。未删除/跳过旧测试，也未擅自安装其他项目依赖。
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
- 本机 cargo check --workspace --locked、设置 YSM_ENGINE_DIR 后的 cargo test --workspace --locked --no-fail-fast（36 项全通过）、pnpm build、git diff --check 均通过。Web 构建仍有既有大 chunk 警告；全仓 fmt 基线差异未整体格式化。
- dev SSH 与只读健康检查通过，服务当前健康；未部署。旧部署脚本会覆盖远端 models.toml（dev 当前 469 个模型），后续仅在明确核对并保留线上配置、备份与回滚的前提下部署。未调用付费上游、未 push。

## Claude Code 2.1.332 tool description compatibility

Actual CC Switch request log returned invalid_input: tool description exceeds 8000 chars. Raise the per-tool UTF-8 byte budget to 64 KiB and bound aggregate descriptions to 512 KiB. No tool description truncation, no relaxation of unknown-field rejection or authentication. Regression covers accepted long descriptions and both hard limits.
