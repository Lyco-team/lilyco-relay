# lilyco-relay 安装、使用与集成指南

本文面向**想快速把 lilyco-relay 跑起来并集成到自己的应用/客户端**的人。
覆盖三种典型场景：

| 场景 | 适用 | 访问方式 |
| --- | --- | --- |
| **A. 私有网关（本机/局域网）** | 个人、家庭、小团队，把上游 hub 包装成一个带风控的 API | 单端口同时提供页面 + API |
| **B. 公共数据面** | 已有域名/反向代理，对外提供 `/v1/*` 与 `/mcp` | 独立 relay-proxy 进程 |
| **C. 前后端分离** | 前端部署在 CDN/静态站，API 单独域名 | CORS 跨域 |

> 所有能力基于 100% MIT 的 Rust 网关；普通 `chat/completions`、`messages`、`models`、`mcp`
> **不需要 Python**（YSM 建模端点 `/v1/ysm/generations` 可选，见 [§9](#9-可选-ysm-建模功能)）。

---

## 1. 快速开始：一键安装（Linux / macOS）

```bash
curl -fsSL https://raw.githubusercontent.com/Lyco-team/lilyco-relay/main/deploy/install.sh | bash
```

脚本做这些事：克隆源码（含编译依赖 `ysm-web`）→ 构建 `relay-proxy` → 构建同源前端 →
生成私有实例配置 → `--init-private` 初始化 → 安装 systemd 用户服务 → 健康检查。

### 常用参数

```bash
curl -fsSL .../install.sh | bash -s -- \
  --mode private \
  --port 8083 \
  --api-key <your-api-key> \
  --hub-url http://127.0.0.1:57900/v1 \
  --hub-key "$HUB_KEY" \
  --model free:a7a-chat \
  --upstream-model workbuddy-cn/hy4flash-free
```

| 参数 | 默认 | 说明 |
| --- | --- | --- |
| `--mode private\|public` | `private` | 私有网关实例 / 公共数据面 |
| `--port N` | `8083` | 监听端口 |
| `--api-key KEY` | 随机 | 固定 API Key（写入实例 `api-key`，0600） |
| `--hub-url URL` | `http://127.0.0.1:57900/v1` | 上游 OpenAI 兼容 base url |
| `--hub-key KEY` | 空 | 上游 key；为空时需手动编辑 `relay.env` 再初始化 |
| `--hub-key-env NAME` | `LILYCO_HUB_KEY` | 上游 key 的环境变量名 |
| `--model ID` | `free:a7a-chat` | 本地暴露的模型 ID |
| `--upstream-model ID` | `workbuddy-cn/hy4flash-free` | 上游模型 ID |
| `--model-sync-limit N` | `1000` | 动态同步模型数量上限 |
| `--use-musl` | 关 | 静态 musl 构建（需 `zig` + `cargo-zigbuild`） |
| `--system` | 关 | 安装为系统级 systemd 服务（需 root） |
| `--skip-web` | 关 | 不构建/挂载前端（纯 API） |
| `--skip-service` | 关 | 只安装文件，不装服务 |
| `-y, --yes` | 关 | 自动确认 |

安装完：

```bash
# 页面 + API 单一地址
open http://127.0.0.1:8083/
# API Key
cat ~/.local/share/lilyco-relay/instance/api-key
curl -s http://127.0.0.1:8083/api/v1/health
```

### Windows（PowerShell 7+）

```powershell
powershell -ExecutionPolicy Bypass -File .\deploy\install.ps1 `
  -Mode public -Port 8091 -HubUrl "http://127.0.0.1:57900/v1" -HubKey "xxx"
```

> Windows 不支持私有网关的 `--init-private`（需要 Unix `0700` 目录权限），脚本默认走
> **public 模式**（`RELAY_CONFIG` + `RELAY_PROXY_BIND`）。需要私有网关请用 Linux/macOS/WSL2。
> 加 `-RegisterTask` 可注册登录自启动计划任务。

---

## 2. 手动安装（完全可控）

适合想理解每一步、或在已有机器上定制的人。

### 2.1 前置依赖

- Rust（edition 2024，stable）、`git`、`curl`
- 前端：`pnpm`（推荐）或 `npm` + Node 20+
- Linux 服务：systemd（用户级需 `loginctl enable-linger $USER` 常驻）
- 可选静态构建：`zig` + `cargo install cargo-zigbuild`

### 2.2 获取源码

`relay-server` 通过 **path 依赖**同级 `ysm-web` 仓库，编译时必须存在：

```bash
git clone https://github.com/Lyco-team/lilyco-relay.git
git clone https://github.com/lilyco-42/ysm-web.git   # 与上一行目录同级
cd lilyco-relay
```

### 2.3 构建二进制

```bash
# GNU 动态链接（推荐，最快）
cargo build --locked --release -p relay-proxy
# 产物：target/release/relay-proxy

# 或静态 musl（适合跨发行版部署 / Radxa ARM 等）
cargo zigbuild --locked --release --target x86_64-unknown-linux-musl -p relay-proxy
cargo zigbuild --locked --release --target aarch64-unknown-linux-musl -p relay-proxy
```

### 2.4 构建同源前端

```bash
cd web
pnpm install --frozen-lockfile
VITE_RELAY_API="" pnpm exec vite build --base=/
# 产物：web/dist/  （资源以 /assets/... 根路径引用，与 API 同源）
```

> 若前端和 API **不同源**，用 `VITE_RELAY_API=http://<api-host>:<port> pnpm exec vite build --base=/`
> 把 API 地址编进前端。

### 2.5 初始化私有网关实例

私有网关把**数据库、key、模型目录、i18n、env**放在一个独立目录（默认 `~/.local/share/lilyco-relay/instance`），
目录必须 `0700`，且必须先写好三个文件：

```bash
INSTANCE="$HOME/.local/share/lilyco-relay/instance"
mkdir -p "$INSTANCE/i18n" && chmod 700 "$INSTANCE"
cp config/i18n/*.toml "$INSTANCE/i18n/"
```

`gateway.toml`（关键：路径必须指向实例自身、`require_paid_wallet = true`、`trusted_proxies = []`）：

```toml
[server]
bind = "0.0.0.0:8083"
public_url = "http://<host-ip>:8083"
portal_verify_url = "http://127.0.0.1:1/disabled"   # 私有网关不用 portal
admin_key_env = "LILYCO_RELAY_UNUSED_ADMIN"

[storage]
db_path = "/home/YOU/.local/share/lilyco-relay/instance/personal.db"
i18n_dir = "/home/YOU/.local/share/lilyco-relay/instance/i18n"
models_file = "/home/YOU/.local/share/lilyco-relay/instance/models.toml"
default_lang = "zh"

[risk]
max_rpm_per_ip = 600
max_auth_fail_per_ip = 10
lockout_secs = 900
max_credits_per_req = 500

[security]
trusted_proxies = []
blocked_ips = []
require_paid_wallet = true
affiliate_rate_bps = 0
```

`models.toml`（一个免费渠道 + 模型；可加多个 `[[models]]`）：

```toml
[[channels]]
id = "upstream-hub"
provider = "openai_compat"
base_url = "http://127.0.0.1:57900/v1"
api_key_env = "LILYCO_HUB_KEY"
weight = 100
enabled = true

[[models]]
id = "free:a7a-chat"
channel_id = "upstream-hub"
upstream_model = "workbuddy-cn/hy4flash-free"
input_per_m = 0
output_per_m = 0
allow_free = true
capabilities = ["tools", "json_schema"]
```

`relay.env`（权限 `0600`，完整字段见 [`deploy/relay.env.example`](../deploy/relay.env.example)）：

```bash
LILYCO_HUB_KEY=your-upstream-key
RELAY_PRIVATE_ALLOW_LAN=1
RELAY_PRIVATE_FIXED_KEY=<your-api-key>
RELAY_PRIVATE_ALLOW_ALL_MODELS=1
RELAY_MODEL_ALIAS_BARE_ID=1
RELAY_MODEL_SYNC_LIMIT=1000
RELAY_WEB_DIR=/home/YOU/.local/share/lilyco-relay/web_dist
```

初始化（DB/key 必须不存在，重复运行会拒绝以防覆盖旧用户数据）：

```bash
set -a; . "$INSTANCE/relay.env"; set +a
~/.local/bin/relay-proxy --init-private "$INSTANCE"
# 输出：Private gateway initialized. API key saved to instance/api-key (0600).
chmod 600 "$INSTANCE/api-key"
```

### 2.6 运行

```bash
# 前台（调试）
set -a; . "$INSTANCE/relay.env"; set +a
~/.local/bin/relay-proxy --private "$INSTANCE"
```

`relay-proxy` 的三种启动方式（来自 `bins/relay-proxy/src/main.rs`）：

| 命令 | 用途 |
| --- | --- |
| `relay-proxy` | 公共数据面：读 `RELAY_CONFIG`（默认 `./config/gateway.toml`）与 `RELAY_PROXY_BIND`（默认 `0.0.0.0:8091`） |
| `relay-proxy --private DIR` | 私有网关：从 `DIR` 读实例配置 |
| `relay-proxy --init-private DIR` | 一次性初始化实例（生成 DB/key），要求目录 `0700` 且文件全新 |

---

## 3. 安装为服务（systemd）

用户级服务（推荐，无需 root）：

```ini
# ~/.config/systemd/user/lilyco-relay.service
[Unit]
Description=lilyco-relay private gateway (:8083)
After=network-online.target

[Service]
Type=simple
WorkingDirectory=%h/.local/share/lilyco-relay/instance
EnvironmentFile=%h/.local/share/lilyco-relay/instance/relay.env
ExecStart=%h/.local/bin/relay-proxy --private %h/.local/share/lilyco-relay/instance
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
```

```bash
systemctl --user daemon-reload
systemctl --user enable --now lilyco-relay.service
loginctl enable-linger "$USER"     # 退出登录后仍常驻
```

系统级服务放到 `/etc/systemd/system/`，把 `EnvironmentFile`/`ExecStart` 改成绝对路径，
`WantedBy=multi-user.target`，用 `sudo systemctl enable --now lilyco-relay.service`。

macOS 可用 `launchd` plist（`launchctl load -w ~/Library/LaunchAgents/...plist`），
`ProgramArguments` 用 `bash -lc 'set -a; . relay.env; set +a; relay-proxy --private ...'`。

---

## 4. API 集成（通用）

统一约定：

- **OpenAI 类**：Base URL `http://<host>:<port>/v1`，端点 `/v1/models`、`/v1/chat/completions`
- **Anthropic 类**：Base URL `http://<host>:<port>`，端点 `/v1/messages`，请求头 `x-api-key` + `anthropic-version: 2023-06-01`
- **鉴权**：`Authorization: Bearer <KEY>` 或 `x-api-key: <KEY>`
- **健康检查**：`GET /api/v1/health`（无需鉴权），返回 `models_count` 等
- **SSE 流式**：OpenAI `stream: true`；Anthropic `stream: true`

### 4.1 curl

```bash
KEY=<your-api-key>
BASE=http://127.0.0.1:8083

# 模型列表
curl -s -H "Authorization: Bearer $KEY" "$BASE/v1/models"

# OpenAI chat
curl -s "$BASE/v1/chat/completions" \
  -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' \
  -d '{"model":"free:a7a-chat","messages":[{"role":"user","content":"1+1?"}],"max_tokens":512}'

# Anthropic messages（Claude Code 协议）
curl -s "$BASE/v1/messages" \
  -H "x-api-key: $KEY" -H 'anthropic-version: 2023-06-01' -H 'Content-Type: application/json' \
  -d '{"model":"free:a7a-chat","max_tokens":512,"messages":[{"role":"user","content":"1+1?"}]}'
```

> `max_tokens` 不要太小（推理模型Recommended ≥ 256），否则可能返回空 content 被判 502。

### 4.2 Python（OpenAI SDK）

```python
from openai import OpenAI

client = OpenAI(
    base_url="http://127.0.0.1:8083/v1",
    api_key="<your-api-key>",
)
resp = client.chat.completions.create(
    model="free:a7a-chat",
    messages=[{"role": "user", "content": "用一句话介绍你自己"}],
)
print(resp.choices[0].message.content)
```

### 4.3 Node.js（原生 fetch）

```js
const r = await fetch("http://127.0.0.1:8083/v1/chat/completions", {
  method: "POST",
  headers: {
    Authorization: "Bearer <your-api-key>",
    "Content-Type": "application/json",
  },
  body: JSON.stringify({
    model: "free:a7a-chat",
    messages: [{ role: "user", content: "1+1?" }],
  }),
});
console.log((await r.json()).choices[0].message.content);
```

### 4.4 Claude Code / CC Switch

在客户端配置里选 **Anthropic 兼容**，Base URL 填 `http://<host>:<port>`，API Key 填网关 key，
模型填网关暴露的 ID（如 `free:a7a-chat`）。网关负责协议转换、工具调用映射与结算。
参考 [`docs/claude-code-compat.md`](claude-code-compat.md)。

### 4.5 其他 OpenAI 兼容客户端

任何支持自定义 Base URL 的客户端（Open WebUI、LobeChat、Cherry Studio、Continue、Cursor 等）
都按 §4.1 的 OpenAI 类配置即可：Base URL `/v1`、Key、模型 ID 三项。

---

## 5. 手机 / 局域网单一地址（实测方案）

目标：手机和网关在同一 Wi-Fi，**浏览器打开一个地址就能聊天，App 也用同一个地址**。

前置：网关 `bind = "0.0.0.0:8083"` 且 env 中 `RELAY_PRIVATE_ALLOW_LAN=1`，
`RELAY_WEB_DIR` 指向已构建的前端目录（同源挂载）。

```
手机浏览器： http://<host-ip>:8083/          ← Lilyco AI Studio 页面（自动选模型）
App OpenAI 类 Base URL： http://<host-ip>:8083/v1
App Anthropic 类 Base URL： http://<host-ip>:8083
API Key： <your-api-key>
```

验证：

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://<host-ip>:8083/            # 200 页面
curl -s http://<host-ip>:8083/api/v1/health | python3 -c 'import json,sys;print(json.load(sys.stdin)["models_count"])'
curl -s -o /dev/null -w '%{http_code}\n' -H 'Authorization: Bearer <your-api-key>' \
  -H 'Content-Type: application/json' \
  -d '{"model":"free:a7a-chat","messages":[{"role":"user","content":"hi"}],"max_tokens":256}' \
  http://<host-ip>:8083/v1/chat/completions                                # 200
```

同源前端由 `RELAY_WEB_DIR` 挂载（见 `crates/relay-server/src/lib.rs` 的 `build_proxy_app`）：
- 目录存在 → 页面与 API 同端口（`ServeDir` fallback）
- 目录不存在 → 自动退化为纯 API（安全默认）

> 回退：`RELAY_WEB_DIR` 删除后重启服务，8083 变纯 API；前端也可单独静态托管（§2.4 的跨源构建）。

---

## 6. 配置速查

### 6.1 环境变量

| 变量 | 默认 | 作用 |
| --- | --- | --- |
| `RELAY_CONFIG` | `./config/gateway.toml` | 公共数据面的配置文件路径 |
| `RELAY_PROXY_BIND` | `0.0.0.0:8091` | 公共数据面监听地址 |
| `RELAY_ADMIN_KEY` | — | 控制面 admin key（`gateway.toml` 的 `admin_key_env`） |
| `RELAY_PRIVATE_ALLOW_LAN` | 关 | 允许私有网关绑定非 loopback（手机访问需开） |
| `RELAY_PRIVATE_FIXED_KEY` | 空 | 固定 API Key（空则 bootstrap 随机生成） |
| `RELAY_PRIVATE_ALLOW_ALL_MODELS` | 关 | seed 所有渠道并允许 key 调用全部模型（对接 hub 需开） |
| `RELAY_MODEL_ALIAS_BARE_ID` | 关 | 裸 ID 回退查 `free:<id>` |
| `RELAY_MODEL_SYNC_LIMIT` | 600 | 动态模型同步上限 |
| `RELAY_WEB_DIR` | `./web_dist` | 同源前端目录；不存在则纯 API |
| `YSM_ENGINE_DIR` | `./ysm-engine` | YSM Python worker 目录（仅建模功能需要） |

私有网关的**安全默认值**很保守：仅 loopback、无 trusted proxies、钱包隔离、合法 RPM。
`--init-private` 会校验这些约束，违反即拒绝启动（零信任）。

### 6.2 端口总览

| 端口 | 用途 |
| --- | --- |
| `8091` | relay-proxy 公共数据面默认端口 |
| `8090` | 老 gateway.toml 示例默认端口 |
| `8092` | relay-admin 控制面默认端口 |
| `8083` | 本指南私有网关示例（单端口页面 + API） |
| `57900` | 示例上游 hub（常通过 SSH 反向隧道提供） |

### 6.3 模型 ID 规则

- `free:<id>`：静态 free 模型，零费率、`allow_free = true`
- 裸 ID（如 `workbuddy-cn/auto`）：开启 `RELAY_MODEL_ALIAS_BARE_ID=1` 后，精确匹配失败回退查 `free:<id>`
- 动态同步：上游 `/v1/models` 的模型按 `RELAY_MODEL_SYNC_LIMIT` 同步进账本

---

## 7. 运维

### 7.1 常用命令

```bash
systemctl --user status lilyco-relay.service
systemctl --user restart lilyco-relay.service
journalctl --user -u lilyco-relay.service -f
curl -s http://127.0.0.1:8083/api/v1/health
```

### 7.2 升级（二进制 + 前端可独立热替换）

```bash
cd lilyco-relay && git pull --ff-only
cargo build --locked --release -p relay-proxy

# 备份旧二进制，原子替换
cp ~/.local/bin/relay-proxy ~/.local/bin/relay-proxy.bak
cp target/release/relay-proxy ~/.local/bin/relay-proxy
systemctl --user restart lilyco-relay.service

# 仅前端热替换（零后端重启）
cd web && VITE_RELAY_API="" pnpm exec vite build --base=/
cp -a dist/. ~/.local/share/lilyco-relay/web_dist/
```

> 运行中不要直接覆盖二进制（`scp` 到正在执行的路径会失败）：先停服务或传 `.new` 再 `mv -f`。

### 7.3 备份

实例目录整体即是全部状态（DB / key / 配置 / i18n）：

```bash
tar czf lilyco-relay-backup-$(date +%F).tar.gz \
  -C ~/.local/share lilyco-relay
```

### 7.4 回滚

```bash
# 二进制回滚
cp ~/.local/bin/relay-proxy.bak ~/.local/bin/relay-proxy
systemctl --user restart lilyco-relay.service

# 退回纯 API（去掉同源页面）
sed -i '/RELAY_WEB_DIR/d' ~/.local/share/lilyco-relay/instance/relay.env
systemctl --user restart lilyco-relay.service
```

---

## 8. 排障

| 现象 | 原因 / 处理 |
| --- | --- |
| `--init-private` 报 `private instance directory must be owner-only (0700)` | `chmod 700` 实例目录 |
| 报 `missing ... credential` | `relay.env` 未设置 channel 的 `api_key_env` 变量 |
| 报 `fresh database and key paths` | DB 或 api-key 已存在；这是防覆盖保护，换目录或先备份删除 |
| 启动后 `models_count` 很少 | 动态模型同步是后台异步的，等几秒再查 |
| chat 返回 `upstream_failed: channel ... cooling down` | 上游连续失败触发熔断；修好上游后重启服务清冷却 |
| 上游走 SSH 隧道且每 5 秒断 | **SSH mux 复用**导致 `-R` 端口冲突：隧道 ExecStart 必须加 `-o ControlPath=none -o ControlMaster=no`（`ControlMaster=no` 单独不够），并用 `ssh -O exit` 关掉旧 mux 主连接释放端口 |
| 推理模型返回空 content / 502 | `max_tokens` 太小；调到 ≥ 256 |
| 页面 404 但 API 200 | `RELAY_WEB_DIR` 路径不对或未构建前端 |
| 401 | Key 错误；检查 `instance/api-key` 内容 |

诊断路径：

```bash
journalctl --user -u lilyco-relay.service -n 100 --no-pager
curl -s http://127.0.0.1:8083/api/v1/health
cat ~/.local/share/lilyco-relay/instance/relay.env   # 注意含密钥
```

---

## 9. 可选：YSM 建模功能

`/v1/ysm/generations`（角色 ZIP / 三视图自检）依赖 `ysm-web/engine` 的 Python venv，
普通 API 不需要。启用：

```bash
cd ysm-web
python3 -m venv engine/.venv
engine/.venv/bin/python -m pip install -r engine/requirements.txt
# relay.env 中：
# YSM_ENGINE_DIR=/abs/path/to/ysm-web/engine
```

---

## 10. 安全最佳实践

- **密钥不入库**：实例 `api-key`、`relay.env` 均 `0600`，目录 `0700`；数据库仅存 key 哈希。
- **最小暴露**：默认仅 loopback；需要局域网才开 `RELAY_PRIVATE_ALLOW_LAN=1`，且用防火墙限制网段。
- **零信任**：`gateway.toml` 保持 `trusted_proxies = []`、`require_paid_wallet = true`；
  不要在公共网关关闭钱包隔离。
- **不要信任未知字段**：协议层 `deny_unknown_fields`，不要为图方便放松。
- **不要用签到/赠分额度跑高成本模型**：双钱包隔离 + 预扣核销保证只有实付余额可消费付费模型。
- **定期备份实例目录**，升级前保留旧二进制。
- 仅使用 MIT 依赖，无 AGPL/GPL 风险，可安全闭源商用与私有化交付。

---

## 11. 参考

- 架构：[docs/architecture.md](architecture.md)、[docs/ARCHITECTURE_MULTI_BINARY.md](ARCHITECTURE_MULTI_BINARY.md)
- 私有网关：[docs/changes/private-gateway.md](changes/private-gateway.md)、[docs/changes/a7a-lan-private.md](changes/a7a-lan-private.md)
- 同源前端：[docs/changes/proxy-same-origin-frontend.md](changes/proxy-same-origin-frontend.md)
- Claude 兼容：[docs/claude-code-compat.md](claude-code-compat.md)
- env 样例：[deploy/relay.env.example](../deploy/relay.env.example)
- 一键脚本：`deploy/install.sh` / `deploy/install.ps1`
