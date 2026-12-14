# A7a LAN private gateway（局域网私有网关）

## Goal
让手机在同局域网内，通过 Radxa A7a 使用本机 BuddySwitch/hub 聚合 API：
`手机 → Radxa:8083 → 反向 SSH 隧道 → 本机 lilyco-hub:57900 → BuddySwitch 号池`。
沿用 `feat/private-gateway` 分支的鉴权、钱包隔离、风控、熔断，不引入生产账号或真实扣费。

## Design & Why
在隔离 worktree 的新分支 `a7a-lan-private` 上做 3 处最小改动，全部由显式 env 开关控制，默认行为不变：

1. `relay-server/private_gateway.rs`
   - `RELAY_PRIVATE_ALLOW_LAN=1`：允许私有实例绑定到非 loopback 地址（局域网入口）。默认仍强制 loopback。
   - `RELAY_PRIVATE_FIXED_KEY`：bootstrap 时用 operator 指定的固定 key 替代随机 key（仍只存 hash，明文写 `api-key` 0600）。本次设为手机原密码 `030142`（裸 key，无前缀），使手机只改 URL、不改 Key。
     * 关键设计：`upstream.verify_api_key` 直接对用户提供的 Bearer token 做 SHA-256 查表，没有 `sk-l42-` 前缀硬校验；错误信息里提到前缀只是文案。因此裸 key 可安全用于专用私有实例。
   - `RELAY_PRIVATE_ALLOW_ALL_MODELS=1`：key 的 allowed_models 置空（允许全部模型），并把 TOML `[[channels]]` 按 env key 注入本地 ledger，使启动时可同步上游完整模型目录。
2. `relay-engine/ledger/wallet.rs`
   - 新增 `issue_key_with_secret(username, req, Option<&str>)`；原 `issue_key` 保持随机 key 行为不变。
3. `relay-engine/upstream.rs`
   - `RELAY_MODEL_SYNC_LIMIT`：配置单次 `/v1/models` 同步上限（默认 120 不变），以便一次性拉全 hub 的 ~549 个模型。

为何不用独立 Python 转发器：用户明确要求复用自有 repo `lilyco-relay`；该 repo 已有完整的零信任鉴权、风控和协议适配。

## 测试证据（本机 x86，等价源码）
- `cargo check -p relay-proxy`、`cargo build --locked -p relay-proxy` 通过（仅 1 个既有 dead_code warning）。
- `--init-private` 生成固定 key `030142`（裸 key），`api-key` 权限 0600。
- 启动后 `/api/v1/health` → `models_count: 550`（1 静态 + 549 hub 同步）。
- `/v1/models` 返回 550 个 `free:` 前缀模型（零费率）。
- 非流式 `POST /v1/chat/completions`（`free:workbuddy-cn/hy4flash-free`）→ HTTP 200，content="OK"。
  注：若 `max_tokens` 过小（如 40），模型先产出 reasoning 后 content 为空，引擎返回 502 并自动退还预扣（0 扣费）——这是既有模型/引擎行为，加大 max_tokens 后正常。
- 流式 `stream:true` → SSE 18 帧，正常 `[DONE]`。
- `/api/v1/health`、`/v1/models`、`/v1/chat/completions`(非流式/SSE)、`/v1/messages` 均通过；错误 key 401；重启后模型仍 200。

## 部署（Radxa A7a）
- 二进制：`aarch64-unknown-linux-musl` 静态链接，部署到 `~/.local/bin/a7a-relay-proxy`。
- 实例目录：`~/.local/share/a7a-private/`（0700），含 `gateway.toml`、`models.toml`、`personal.db`、`api-key`(0600)、`i18n/`。
- env：`A7A_HUB_KEY`（hub key）、`A7A_UNUSED_ADMIN`、`RELAY_PRIVATE_ALLOW_LAN=1`、`RELAY_PRIVATE_ALLOW_ALL_MODELS=1`、`RELAY_PRIVATE_FIXED_KEY=030142`、`RELAY_MODEL_SYNC_LIMIT=600`。
- systemd user 服务：`a7a-private-relay.service`，监听 `0.0.0.0:8083`，enable + linger 常驻。
- 验证通过：`/api/v1/health` 200（models_count=551）、`/v1/models` 551 个、非流式/SSE chat 200、`/v1/messages` 200、错误 key 401、重启后恢复。
- **手机配置**：Base URL `http://192.168.10.165:8083/v1`，API Key `030142`（与旧 Python 中转相同，只改 URL）。旧 Python relay（8081）保留作为回滚。

## 回滚
- 代码：删除分支 `a7a-lan-private`；worktree 用 `git worktree remove /home/lilyco/code/lilyco-relay-monthly` 后恢复原 `feat/private-gateway` 分支。
- 运行：`a7a-lan-relay.service`（Python 8081 中转）与 `a7a-private-relay.service`（repo 8083）互不影响；停用 8083 服务后，手机把 URL 改回 `http://192.168.10.165:8081/v1`（Key 仍为 `030142`）即回到纯 Python 中转。
- 上游 hub key 与账号配置完全未改动。
