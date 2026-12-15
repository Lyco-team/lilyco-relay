# Proxy: opt-in static frontend on the same origin (`RELAY_WEB_DIR`)

## Goal
让手机只记**一个地址**：`http://192.168.10.165:8083/`，既能打开 Lilyco AI Studio 前端页面，
又直接调用同源 API（`/v1/*`）。不再需要单独记 8085 静态端口；解决用户访问 `8083/` 得到 404 的问题。

## Design & Why
`relay-proxy --private` 用的 `build_proxy_app()` 只挂数据面路由（`proxy_routes()`），根路径没有静态文件 → 404。
`build_app()` 已有 `ServeDir` + `RELAY_WEB_DIR` 的能力，本改动把同样的能力以**向后兼容**的方式带到 proxy：

- `build_proxy_app()` 新增：仅当 `RELAY_WEB_DIR` 指向**已存在的目录**时，挂 `ServeDir` 作 fallback。
  未设置 / 空 / 目录不存在时，router 仍是纯 API（公共部署零影响）。
- 抽出纯函数 `resolve_web_dir(Option<String>)`（trim + 判空 + `is_dir`），便于单测、避免并发 env 竞争。
- 前端改用**同源相对路径**构建（`VITE_RELAY_API=""` + `vite build --base=/`）：
  `API_BASE` 走同源 `/v1/*`，不再写死 `http://...:8083`，因此页面和 API 同源于 8083。
- 复用既有 `hot_frontend_cache_headers` 中间件：`index.html` 带 `no-cache`，前端可热替换。

未新增依赖、未改 API 契约、未碰鉴权 / 账本 / 风控 / 密钥。`UpstreamRouter` / `RouterState` 字段数不变（Rule of 4）。

## Config
私有实例 `relay.env` 增加：
```
RELAY_WEB_DIR=/home/radxa/.local/share/a7a-relay-web
```
该目录存放仓库 `web/dist` 构建产物（`pnpm exec vite build --base=/`，`VITE_RELAY_API` 留空）。

## Test Evidence
- `cargo check -p relay-server --locked` ✅
- `cargo clippy -p relay-server --all-targets --locked -- -D warnings` ✅
- `cargo test -p relay-server --locked frontend_dir_tests` ✅（1 passed；`resolve_web_dir` 判空/判不存在/去空格）
- 既有 `full_e2e_openai_anthropic_risk_and_zero_trust` 在本机失败（缺 `ysm-engine` 二进制，os error 2）；
  已用 `git stash` 在干净 main 上复现同样失败，确认是既有环境问题、非本改动引入；CI 会 build ysm-web，不受影响。
- 浏览器真机（Radxa A7a，单端口）：访问 `http://192.168.10.165:8083/`：
  - 根路径 HTTP 200 且返回 Lilyco AI Studio `index.html`；
  - `/assets/*` 静态资源 200；`index.html` 缓存头 `no-cache`；
  - `/api/v1/health`、`/v1/models` 仍 200；
  - 对话演练场自动选中 `free:a7a-chat`，填 Key `030142` 后 SSE 返回 “1+1等于2。”（首字 4561ms / 329 tokens）。

## Rollback
- 代码：revert 本提交。
- 运行态：删除 `relay.env` 中的 `RELAY_WEB_DIR` 并重启 `a7a-private-relay.service`，网关即回到纯 API（8083/ 恢复 404）。
- 前端：页面为外置静态产物，覆盖 `RELAY_WEB_DIR` 目录即可热替换，无需重启 Rust。
- 旧路径 `http://192.168.10.165:8085/` 仍可用（独立 python 静态服务），作为回退入口保留。
