# Engine: opt-in bare-model-ID alias for private gateways

## Goal
让 Radxa A7a 私有网关（`relay-proxy --private`）同时接受**裸模型 ID**和 `free:` 前缀 ID，
使手机上已配置好的旧模型名（例如 `workbuddy-cn/auto`）无需改动即可继续工作。

## Design & Why
私有网关把 hub 上游模型统一以零费率的 `free:` 前缀暴露（`free:workbuddy-cn/auto`），
而旧 LAN relay（8081）用的是裸 ID（`workbuddy-cn/auto`）。迁移到新网关后，所有旧配置
会因 `model_not_found` 404 而失效。

- `UpstreamRouter::find_model()` 在精确匹配失败后，若开启 `RELAY_MODEL_ALIAS_BARE_ID`，
  且请求 ID 没有 `free:` 前缀，则回退查 `free:{id}`。
- 兼容开关默认为**关闭**，公共部署行为完全不变；只有私有网关实例显式开启。
- 通过 `OnceLock<bool>` 在进程启动时读取一次 env，避免每次请求读环境变量。
- 别名解析抽成纯函数 `bare_alias_for()`，对空串 / 已带前缀 ID 返回 `None`，防止重复前缀。
- 未新增结构体字段：`UpstreamRouter`（4 字段）与 `RouterState`（4 字段）均保持 Rule of 4 合规。
- 鉴权仍按 alias 后的 `ModelConfig.id`（`free:...`）校验 key scope；未改动密钥、账本、风控。

## Config
在私有实例 `relay.env` 增加：
```
RELAY_MODEL_ALIAS_BARE_ID=1
```

## Test Evidence
- `cargo test -p relay-engine --locked`：18 passed，含新增 `bare_alias_only_applies_to_unprefixed_ids`。
- `cargo clippy -p relay-engine --all-targets --locked -- -D warnings`：通过。
- `rustfmt --check` 的差异均为文件既有基线格式（imports 顺序 / if 格式），本次未引入格式化噪音。
- 部署后端到端验证（待部署后补充）：裸 ID `workbuddy-cn/auto` 与 `free:workbuddy-cn/auto` 均返回 HTTP 200。

## Rollback
- 代码：revert 本提交。
- 运行态：删除 `relay.env` 中的 `RELAY_MODEL_ALIAS_BARE_ID=1` 并重启 `a7a-private-relay.service`，
  或把手机模型名改回 `free:` 前缀。无需改前端。
