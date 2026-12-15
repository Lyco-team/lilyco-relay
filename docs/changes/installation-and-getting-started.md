# 一键安装与集成教程（install.sh / install.ps1 / GETTING_STARTED）

日期：2026-12-15。目标：让第三方无需读源码即可安装、集成、运维 lilyco-relay。
不改任何 Rust 业务代码、鉴权、账本、风控或线上配置。

## Goal / Design & Why

- 新增 `deploy/install.sh`：Linux/macOS 一键完成源码+ysm-web 编译依赖克隆、
  `relay-proxy` 构建、同源前端构建、`--init-private` 实例初始化、systemd 用户/系统服务、
  健康检查。幂等、参数显式、支持 `--skip-web`/`--skip-service`/`--use-musl`/`--system`。
- 新增 `deploy/install.ps1`：Windows 版（public 模式；`--init-private` 需 Unix 0700，
  Windows 不支持，故走 `RELAY_CONFIG`+`RELAY_PROXY_BIND`，可选 `-RegisterTask` 计划任务）。
- 新增 `deploy/relay.env.example`：逐字段注释的私有网关环境变量样例，**仅占位符无真实密钥**。
- 新增 `docs/GETTING_STARTED.md`：三种部署模式、手动/一键安装、配置速查、
  OpenAI/Anthropic/Claude Code/Python/Node/curl 集成、手机局域网单端口、运维备份回滚、
  排障（含 SSH mux 隧道断线根因）、YSM 可选功能、安全最佳实践。
- README 增加一键安装入口与教程链接。

## 关键事实（来自源码核验，避免臆测）

- `relay-proxy` 三种启动：`[]`（公共，读 `RELAY_CONFIG`/`RELAY_PROXY_BIND`）、
  `--private DIR`、`--init-private DIR`（要求目录 0700、DB/key 全新）。
- 编译依赖同级 `ysm-web`（path 依赖），CI/脚本必须先克隆。
- `--init-private` 校验：不得有 trusted proxies、`require_paid_wallet=true`、
  目录 owner-only、channel key 环境变量非空、模型零费率且唯一。
- `RELAY_WEB_DIR` 目录存在才挂同源前端，否则退化为纯 API。
- 本机 GitHub 仓库 `Lyco-team/lilyco-relay` 当前**无 Release/Tag**，CI 仅交叉编译
  `-p relay-server` 且**不上传产物**，故脚本从源码构建，不编造 releases 下载链接。

## 验证

- `bash -n deploy/install.sh` 通过；`--help` 输出正常。
- 用仓库已构建 `target/debug/relay-proxy` 实测生成的 gateway.toml/models.toml/relay.env
  经 `--init-private` 成功初始化，固定 key 正确写入 `api-key`（0600）。
- `docs/GETTING_STARTED.md` 全部相对链接目标存在。
- 密钥/IP 全部替换为占位符（`<your-api-key>` / `<host-ip>`），无真实凭据入库。

## 回滚

本变更仅新增文档/脚本并修改 README；删除这些新增文件、还原 README 即可，
不影响任何二进制、配置、数据库或线上部署。
