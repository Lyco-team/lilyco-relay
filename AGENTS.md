# Lilyco Relay — Agent Instructions

本文件适用于整个 `lilyco-relay` Cargo workspace。开始任何项目操作前必须遵守本文件。

## 0. 工程规范（强制）

先阅读并遵循以下规范源文件：
- `/home/lilyco/code/lyco_dev/SKILL.md`
- `/home/lilyco/code/lyco_dev/resources/rule-of-four.md`
- `/home/lilyco/code/lyco_dev/resources/rust-ecosystem-reuse.md`
- `/home/lilyco/code/lyco_dev/resources/roi-and-security.md`
- `/home/lilyco/code/lyco_dev/resources/cross-platform-and-testing.md`

六大支柱并列：稳定性、可维护性、模块化、ROI、安全性、生态复用。遵守零信任强类型边界和 Rule of 4：
- 领域类型默认不超过 4 个字段；外部协议 DTO、配置 DTO、数据库映射等可按契约例外，但必须在类型上方写明例外原因。
- 函数不超过 4 个参数，逻辑嵌套不超过 4 层；优先使用语义化值对象、early return 和 `?`。
- 目录每层不超过 4 个子目录，深度不超过 4 层。
- 业务参数、费率、限流、端点和 i18n 文案外置 TOML；禁止把密钥写入源码。
- 生产错误使用结构化错误类型；不吞错，不在生产代码中使用未受控 `.unwrap()`、`.expect()` 或 `panic!`。
- 引入依赖前检查维护状态、MSRV、许可证（MIT/Apache-2.0/BSD/ISC/Zlib 优先）、传递依赖、RustSec 和 feature flags；禁止 AGPL/GPL 传染风险。
- 测试失败必须修代码或确认真实需求变更，禁止削弱断言刷绿。

## 1. 项目边界与不变量

当前 Cargo workspace：
- `relay-core`：领域类型、配置、错误、计费公式和协议基础类型。
- `relay-risk`：独立风控策略。
- `relay-engine`：上游模型路由、HTTP/SSE、渠道容错、账本与数据库。
- `relay-server`：薄 HTTP 路由与 API 适配。
- `bins/relay-proxy`、`bins/relay-admin`、`bins/relay-worker`：独立进程入口。

**必须保留**现有鉴权、模型权限、IP 白名单、限流、防刷、钱包隔离、预扣/结算/退款、渠道池和熔断逻辑。协议适配不得绕过这些链路，不得更改用户密钥，不得记录原始凭据、敏感 prompt 或工具参数。

外部 API 必须使用明确 DTO 和字段白名单。不得全局移除 `#[serde(deny_unknown_fields)]`；兼容扩展只能逐字段、逐协议加入类型化 DTO，并为未知字段保留拒绝行为。不得静默丢弃 tools、tool_calls、tool_results、thinking 或 context 参数；暂不支持的语义应明确报错并说明能力边界。

协议目标：
- Claude Code：Anthropic Messages、count_tokens、真实 Anthropic SSE 事件、工具调用往返、thinking/effort 的明确转换。
- OpenAI/Codex：Chat Completions 与 Responses API 及对应流式事件。
- 其他 Coding Agent：复用统一协议适配层，不在 handler 内堆积厂商分支。

账本目标：一次请求只结算一次；失败退还预扣；流式取消/EOF 不得遗留 hold；按可验证的实际用量结算，无法精确计量时必须记录明确的估算策略。

## 2. 当前工程状态提示

- 项目路径：`/home/lilyco/code/lilyco-relay`。
- 开发规范来源：`/home/lilyco/code/lyco_dev`。
- 开发分支按 `main`（稳定）→ `dev`（集成）→ 短生命周期 `feat/*` / `fix/*` 执行；禁止直接推送 main。
- 推送前必须核验 `git remote -v` 与目标仓库。不得在 remote 指向不明或错误时盲目 push。
- 不得覆盖或删除与当前任务无关的未跟踪文件/目录；执行清理前先检查 Git 状态并备份。
- 不经明确授权不得部署生产、修改线上凭据或执行真实充值/扣费操作。

## 3. 当前已确认依赖（优先复用）

| 库 | 职责 | 规则 |
|---|---|---|
| axum | HTTP 路由、提取器、SSE 响应 | 已在用，优先复用 |
| reqwest | HTTP 客户端、连接池、流式请求 | 已在用，优先复用 |
| serde / serde_json | 类型化协议与 JSON | 已在用；JSON Value 仅限外部动态 schema 等边界 |
| futures-util | 异步流转换 | 已在用，优先复用 |
| eventsource-stream | SSE 解析 | 已在用，优先复用 |
| async-stream | 异步流生成 | 已在用，优先复用 |
| tokio | 异步运行时、取消与超时 | 已在用，优先复用 |
| tower / tower-http | 中间件、限流、HTTP 观测 | 已在用，优先复用 |
| bytes | 字节缓冲 | 已在用，优先复用 |
| thiserror | 库层类型化错误 | 已在用，优先复用 |
| secrecy | 密钥封装 | 已在用，优先复用 |
| dashmap | 并发状态 | 已在用，优先复用 |
| turso | 当前账本数据库 | 保持现有实现；数据库迁移须单独评审 |

以当前 `Cargo.toml`、`Cargo.lock` 和 `cargo tree` 为准；禁止无理由升级已有依赖或引入同类替代库。

## 4. Rust 开源库与技术选型指南（Lilyco Relay）

选型入口：
- Awesome Rust: https://github.com/rust-unofficial/awesome-rust
- crates.io: https://crates.io/；API 文档：https://docs.rs/
- RustSec: https://rustsec.org/
- Awesome Rust 是发现候选库的索引，不是强制依赖列表；禁止仅根据 Star 数决定依赖。

### 基础设施候选

| 库 | 上游 | 用途 |
|---|---|---|
| hyper / http-body-util | https://github.com/hyperium/hyper / https://github.com/hyperium/http-body | HTTP 底层与流式 body，仅在 axum/reqwest 不足时直接使用 |
| tokio-util | https://github.com/tokio-rs/tokio | CancellationToken、流适配 |
| tracing / tracing-subscriber | https://github.com/tokio-rs/tracing | 结构化日志、跨请求 trace |
| anyhow | https://github.com/dtolnay/anyhow | 应用边界错误；库层优先 thiserror |
| zeroize | https://github.com/RustCrypto/utils | 敏感内存清理 |
| rustls | https://github.com/rustls/rustls | TLS；不得为修复连通性关闭证书验证 |
| sqlx | https://github.com/launchbadge/sqlx | SQL、事务；保持现有 Turso 账本实现，迁移需独立评审 |
| moka | https://github.com/moka-rs/moka | TTL 缓存；不得缓存或串用跨租户授权结果 |

### AI 协议与 Agent 候选

P0 = 当前 Claude Code 兼容性；P1 = 后续多厂商/Responses 扩展；P2/P3 = 长期选型。候选不等于已安装、已通过许可审核或已验证兼容性。

| 级别 | 项目 | 上游 | 接入策略 |
|---|---|---|---|
| P0 | async-openai | https://github.com/64bit/async-openai | 评估 OpenAI 请求、响应、工具类型；SDK 不是服务端完整协议转换器 |
| P0 | rig | https://github.com/0xPlaygrounds/rig | 参考多厂商模型和工具调用实现；不替换账本或整体运行时 |
| P0 | aisix | https://github.com/api7/aisix | 参考 OpenAI/Anthropic 网关、协议转换与路由；先核验源码和许可 |
| P1 | genai | https://github.com/jeremychone/rust-genai | 多厂商 Rust 客户端候选 |
| P1 | aichat | https://github.com/sigoden/aichat | 多厂商适配、CLI 工具调用参考；仅在许可兼容时复用代码 |
| P2 | TensorZero | https://github.com/tensorzero/tensorzero | 网关观测、评测、路由设计参考 |
| P2 | rmcp | https://github.com/modelcontextprotocol/rust-sdk | MCP 客户端/服务端 |
| P3 | candle | https://github.com/huggingface/candle | 本地推理；独立服务评估，不进入当前修复关键路径 |

### 测试、性能与安全候选

| 库/工具 | 上游 | 用途 |
|---|---|---|
| wiremock | https://github.com/LukeMathWalker/wiremock-rs | Mock 上游 HTTP 与故障场景 |
| insta | https://github.com/mitsuhiko/insta | 请求/响应与 SSE 快照回归，脱敏 fixture |
| proptest | https://github.com/proptest-rs/proptest | JSON/流式边界、状态机属性测试 |
| nextest | https://github.com/nextest-rs/nextest | 并行测试与 CI |
| criterion | https://github.com/bheisler/criterion.rs | 协议转换和流解析基准 |
| cargo-audit | https://github.com/rustsec/rustsec | 依赖漏洞审计 |
| cargo-deny | https://github.com/EmbarkStudios/cargo-deny | 许可证、漏洞、重复依赖、来源策略 |
| opentelemetry | https://github.com/open-telemetry/opentelemetry-rust | 跨服务 trace / metrics（按需） |
| metrics | https://github.com/metrics-rs/metrics | 请求耗时、TTFT、错误率、渠道指标 |

## 5. 协议开发规则

- `relay-core`：只放稳定、强类型的领域和通用请求模型；外部协议镜像 DTO 应放在专门的 `relay-protocol` crate，避免 Anthropic/OpenAI 细节污染账本核心。
- `relay-protocol`：显式类型化 OpenAI Chat、Anthropic Messages、Responses DTO 与转换；每个支持的字段必须有明确的映射、保留或拒绝策略。
- `relay-engine`：复用现有 reqwest + SSE 解析；处理工具调用 ID、参数分片、finish reason、用量、超时、取消和错误传播。
- `relay-server`：只负责鉴权后调用 engine 和将统一响应编码为协议响应；不得在 handler 中实现复杂转换。
- `relay-risk`：安全与计费策略保持独立；不修改密钥、不跨用户复用权限、不记录敏感数据。
- 不支持工具调用的模型必须明确声明能力并返回清晰错误，不得伪造工具能力。
- 流式 SSE 必须按协议事件顺序输出；未知上游事件可安全跳过但必须有可观测记录；错误事件必须脱敏。
- 工具参数是动态 JSON Schema/JSON 值时，仅在协议边界使用受控 JSON 类型；进入业务层前完成对象形状、大小、工具名和调用 ID 校验。

## 6. 当前项目验收矩阵

- [ ] 非流式与流式纯文本。
- [ ] tools / tool_calls / tool_results 往返。
- [ ] 并行工具调用、工具参数增量分片、finish_reason 映射。
- [ ] system、长上下文、图像输入的明确处理。
- [ ] reasoning_effort / Anthropic output_config.effort / thinking 的映射或明确拒绝。
- [ ] metadata / context_management / cache_control 的明确处理。
- [ ] 上游 4xx、429、5xx、超时、断流、取消与 SSE error。
- [ ] 账本预扣、单次结算、退款和流式 EOF 幂等。
- [ ] Claude Code 真机执行（包括多轮工具循环），Codex Responses API 回归。
- [ ] dev 环境真实验证后再考虑生产发布。

## 7. 依赖引入与提交验收

1. 先查工作区依赖、现有代码及 Awesome Rust；同类库已有实现优先复用。
2. 查官方仓库、最新发布、维护状态、MSRV、许可证（包括传递依赖）、RustSec、feature flags 与目标平台；不要猜测版本。
3. 外部源码引用固定 tag/commit，记录来源、版本和许可；不能假定 Awesome Rust 的 CC0 许可覆盖被索引的项目。优先使用 crates.io 正式发布；不直接复制不兼容许可的源码。
4. 一次只引入满足需求的最小依赖；通过 `cargo tree -d` 检查重复依赖。引用仓库放在 `~/code/lilyco-relay-references/`，不把整份仓库直接提交到产品项目。
5. 提交前运行 `cargo fmt --all -- --check`、`cargo check --workspace --locked`、`cargo clippy --workspace --all-targets --locked`、`cargo test --workspace --locked`；可用时补充 `cargo audit`、`cargo deny check`。
6. 格式检查若存在基线差异，不得将全仓库格式化噪音混入功能提交；记录原有差异，只格式化本次修改文件，并单独安排格式整理。
7. 每个原子修复及时提交；commit body 或 `docs/changes/` 记录 Goal、Design & Why、测试证据和回滚方式。
8. 在 dev 环境真实验证后再考虑生产部署；未经授权不要上线、充值或更换凭据。


## CC Switch 优先复用（2026-11-29，用户明确指定）

- 官方仓库 https://github.com/farion1231/cc-switch；参考源码 ~/code/lilyco-relay-references/cc-switch；固定审核版本 e716d8d831e4abe776574b09ad1fe927aa62c2d3。
- 协议转换优先查阅 src-tauri/src/proxy/providers/transform*.rs、streaming*.rs 和测试；用量优先查阅 proxy/usage/parser.rs、handler_config.rs；Web 优先查阅 src/components/usage、providers、proxy 及纯 React/TS 组件。
- CC Switch 为 MIT Tauri 桌面应用，不作为整个运行时依赖；按模块复用并保留 third_party/cc-switch/LICENSE 和源版本记录。不要引入其单用户数据库、OAuth 凭据、Tauri IPC 或桌面系统权限至多租户 Relay。
- 现有 Relay 鉴权、严格 DTO、风险和账本作为独立安全边界；缓存用量只在明确费率后纳入差异计价，不重复扣除或重复计费；未经验证的用量不得视为零。
- UI 复用保持现有 Lilyco 品牌及模型广场设计；图表和数据绑定使用真实后端 API，禁止将桌面数据库作为服务端数据源。

### 全量 CC Switch 复用政策（用户指定）

- 所有适合多租户服务端的 CC Switch 模块均纳入评估：协议、流式修复、用量/成本、渠道与价格、诊断、OAuth、MCP、Skills、Prompts、Sessions、配置导入/导出与 i18n。优先使用上游纯 Rust/TypeScript 实现，按来源 commit 记录、保留许可证及可移植测试。
- 新功能先检查上游是否已经实现；复用台账区分直接复用、适配复用、仅参考、已有等价功能和待移植。禁止将未接入或未测试的模块标记为完成。
- 账户、会话、OAuth、MCP 和 Skills 必须重新审查租户隔离、作用域及权限；不直接复制桌面环境的凭据、全局状态或系统执行权限。禁止伪造厂商签名与成本。
- 默认按独立模块移植、回归测试、提交；上游更新经版本审核后合入，不自动覆盖生产环境。
