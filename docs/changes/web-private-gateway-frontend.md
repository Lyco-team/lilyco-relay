# Web: decouple data-plane load from portal auth & auto-select available model

## Goal
让 Lilyco AI Studio 前端在**私有网关**（如 Radxa A7a 的 `relay-proxy --private`，无主站 portal）下也能正常加载模型并直接对话；同时修复任何 `/api/v1/me` 不可用时模型广场整体空白的问题。

## Design & Why
`App.refreshAll()` 之前把 `fetchHealth()` / `fetchModels()` / `fetchMe(jwt)` 放进同一个 `Promise.all`。
私有网关没有 portal：`/api/v1/me` 返回 404 → `parseJson` 抛错 → 整个 `Promise.all` reject → 被 catch 吞掉，
导致 `setModels()` 从未执行，模型列表为空，默认硬编码的 `deepseek-v4.1-flash` 也无法切换到可用模型。

改动（仅 `web/src/App.tsx`）：
1. 数据面（health + models）与控制面（me + stats）拆成两个独立 `try`，各自容错，互不影响。
2. 模型加载后，若当前选中模型不在返回的目录中，自动选中第一个可用模型（`m.some(...)` 判断）。
   这样前端能自适应任意后端目录（私有网关的 `free:` 前缀模型、公共 portal 的模型），不再硬编码默认值。

无新增依赖，无 API 契约变更，未触碰鉴权 / 账本 / 风控 / 密钥。

## Test Evidence
- `pnpm exec tsc --noEmit` 通过。
- `VITE_RELAY_API=http://192.168.10.165:8083 pnpm exec vite build --base=/` 构建成功（既有大 chunk 警告非致命）。
- 真实浏览器（ego-browser）在 `http://192.168.10.165:8085/` 验证：
  - 访客模式页面正常渲染；
  - 模型自动选中 `free:a7a-chat`（私有网关真实模型）；
  - 填入固定 Key `030142` 后，对话演练场 SSE 流式返回 `1+1等于2。`，统计首字 3335ms / 181 tokens。

## Rollback
- 代码：revert 本提交即可恢复原行为。
- 部署：前端为外置静态产物，回滚只需把旧 `web_dist` 覆盖回 `~/.local/share/a7a-relay-web/`（无需重启 Rust 进程）。
