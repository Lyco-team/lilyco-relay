#!/usr/bin/env bash
# ==============================================================================
# lilyco-relay 一键安装 / 升级脚本 (Linux & macOS)
#
#   一键完成：克隆源码 → 构建 relay-proxy → 构建同源前端 → 初始化私有网关实例
#             → 生成 systemd/launchd 服务 → 启动 → 健康检查
#
# 用法（最简）：
#   curl -fsSL https://raw.githubusercontent.com/Lyco-team/lilyco-relay/main/deploy/install.sh | bash
#   # 或带参数：
#   curl -fsSL .../install.sh | bash -s -- --mode private --port 8083 --api-key <your-api-key> \
#        --hub-url http://127.0.0.1:57900/v1 --hub-key "$HUB_KEY"
#
# 详见 docs/GETTING_STARTED.md。脚本遵循 lyco_dev：显式开关、零信任、可回滚。
# ==============================================================================
set -euo pipefail

# ---------- 可配置项（全部可通过环境变量或命令行覆盖） ----------
REPO_URL="${REPO_URL:-https://github.com/Lyco-team/lilyco-relay.git}"
YSM_REPO_URL="${YSM_REPO_URL:-https://github.com/lilyco-42/ysm-web.git}"
REPO_DIR="${REPO_DIR:-$HOME/.local/src/lilyco-relay}"
YSM_DIR="${YSM_DIR:-$(dirname "$REPO_DIR")/ysm-web}"

INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/share/lilyco-relay}"
BIN_DIR="${BIN_DIR:-$HOME/.local/bin}"
DATA_DIR="${DATA_DIR:-$INSTALL_DIR/instance}"
WEB_DIR="${WEB_DIR:-$INSTALL_DIR/web_dist}"

MODE="${MODE:-private}"            # private | public
PORT="${PORT:-8083}"
API_KEY="${API_KEY:-}"             # 固定 API Key；留空则由 bootstrap 随机生成
HUB_URL="${HUB_URL:-}"             # 上游 OpenAI 兼容 base url，例 http://127.0.0.1:57900/v1
HUB_KEY="${HUB_KEY:-}"             # 上游 key
HUB_KEY_ENV="${HUB_KEY_ENV:-LILYCO_HUB_KEY}"
MODEL_ID="${MODEL_ID:-free:a7a-chat}"
UPSTREAM_MODEL="${UPSTREAM_MODEL:-workbuddy-cn/hy4flash-free}"
MODEL_SYNC_LIMIT="${MODEL_SYNC_LIMIT:-1000}"
BARE_ID_ALIAS="${BARE_ID_ALIAS:-1}"
ALLOW_LAN="${ALLOW_LAN:-1}"        # 私有网关允许非 loopback 绑定（手机同局域网访问）
USE_MUSL="${USE_MUSL:-0}"          # 静态 musl 构建（需 zig + cargo-zigbuild）
SYSTEM_UNIT="${SYSTEM_UNIT:-0}"    # 1 = 系统级 systemd（需 root）
SKIP_WEB="${SKIP_WEB:-0}"          # 1 = 不构建/挂载前端（纯 API）
SKIP_SERVICE="${SKIP_SERVICE:-0}"  # 1 = 只安装文件，不装服务
YES="${YES:-0}"

SERVICE_NAME="${SERVICE_NAME:-lilyco-relay}"

log()  { printf '\033[1;32m[lilyco-relay]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[lilyco-relay]\033[0m %s\n' "$*"; }
die()  { printf '\033[1;31m[lilyco-relay]\033[0m %s\n' "$*" >&2; exit 1; }

# ---------- 参数解析 ----------
usage() {
  cat <<'EOF'
用法: install.sh [选项]
  --mode private|public      模式（默认 private）
  --port N                   监听端口（默认 8083）
  --api-key KEY              固定 API Key（不填则随机生成）
  --hub-url URL              上游 OpenAI 兼容 base url（如 http://127.0.0.1:57900/v1）
  --hub-key KEY              上游 key
  --hub-key-env NAME         上游 key 的环境变量名（默认 LILYCO_HUB_KEY）
  --model ID                 本地模型 ID（默认 free:a7a-chat）
  --upstream-model ID        上游模型 ID（默认 workbuddy-cn/hy4flash-free）
  --model-sync-limit N       模型同步上限（默认 1000）
  --repo-dir DIR             源码目录
  --data-dir DIR             实例数据目录
  --service-name NAME        systemd 服务名（默认 lilyco-relay）
  --use-musl                 静态 musl 构建（需 zig + cargo-zigbuild）
  --system                   安装为系统级 systemd 服务（需 root）
  --skip-web                 不构建/挂载前端（纯 API）
  --skip-service             只安装文件，不安装服务
  -y, --yes                  所有确认自动通过
  -h, --help                 显示帮助
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --mode) MODE="$2"; shift 2;;
    --port) PORT="$2"; shift 2;;
    --api-key) API_KEY="$2"; shift 2;;
    --hub-url) HUB_URL="$2"; shift 2;;
    --hub-key) HUB_KEY="$2"; shift 2;;
    --hub-key-env) HUB_KEY_ENV="$2"; shift 2;;
    --model) MODEL_ID="$2"; shift 2;;
    --upstream-model) UPSTREAM_MODEL="$2"; shift 2;;
    --model-sync-limit) MODEL_SYNC_LIMIT="$2"; shift 2;;
    --repo-dir) REPO_DIR="$2"; YSM_DIR="$(dirname "$REPO_DIR")/ysm-web"; shift 2;;
    --data-dir) DATA_DIR="$2"; shift 2;;
    --service-name) SERVICE_NAME="$2"; shift 2;;
    --use-musl) USE_MUSL=1; shift;;
    --system) SYSTEM_UNIT=1; shift;;
    --skip-web) SKIP_WEB=1; shift;;
    --skip-service) SKIP_SERVICE=1; shift;;
    -y|--yes) YES=1; shift;;
    -h|--help) usage; exit 0;;
    *) die "未知参数: $1（--help 查看用法）";;
  esac
done

# ---------- 环境检查 ----------
OS="$(uname -s)"
log "系统: $OS | 模式: $MODE | 端口: $PORT"

need_cmd() { command -v "$1" >/dev/null 2>&1 || die "缺少命令: $1（请先安装）"; }
need_cmd git
need_cmd curl

# ---------- 1. 获取源码（含同级 ysm-web 编译依赖） ----------
log "[1/6] 准备源码..."
if [ ! -d "$REPO_DIR/.git" ]; then
  mkdir -p "$(dirname "$REPO_DIR")"
  git clone --depth 1 "$REPO_URL" "$REPO_DIR"
else
  log "源码已存在，拉取更新: $REPO_DIR"
  (cd "$REPO_DIR" && git pull --ff-only) || warn "git pull 失败，使用当前版本继续"
fi

# relay-server 通过 path 依赖同级 ysm-web；编译时必须存在
if [ ! -d "$YSM_DIR/.git" ]; then
  log "克隆编译依赖 ysm-web -> $YSM_DIR"
  git clone --depth 1 "$YSM_REPO_URL" "$YSM_DIR"
else
  log "ysm-web 已存在: $YSM_DIR"
fi

cd "$REPO_DIR"

# ---------- 2. 构建 relay-proxy ----------
log "[2/6] 构建 relay-proxy（这可能需要几分钟）..."
BIN_NAME="relay-proxy"
if [ "$USE_MUSL" = "1" ]; then
  need_cmd zig
  cargo install cargo-zigbuild 2>/dev/null || true
  HOST_ARCH="$(uname -m)"
  case "$HOST_ARCH" in
    x86_64) TARGET="x86_64-unknown-linux-musl";;
    aarch64|arm64) TARGET="aarch64-unknown-linux-musl";;
    *) die "不支持的架构: $HOST_ARCH";;
  esac
  cargo zigbuild --locked --release --target "$TARGET" -p relay-proxy
  BIN_SRC="$REPO_DIR/target/$TARGET/release/$BIN_NAME"
else
  cargo build --locked --release -p relay-proxy
  BIN_SRC="$REPO_DIR/target/release/$BIN_NAME"
fi
[ -f "$BIN_SRC" ] || die "构建失败，找不到二进制: $BIN_SRC"

mkdir -p "$BIN_DIR" "$INSTALL_DIR"
install -m 0755 "$BIN_SRC" "$BIN_DIR/$BIN_NAME"
log "二进制已安装: $BIN_DIR/$BIN_NAME"

# ---------- 3. 构建同源前端 ----------
if [ "$SKIP_WEB" = "0" ]; then
  log "[3/6] 构建同源前端..."
  cd "$REPO_DIR/web"
  if command -v pnpm >/dev/null 2>&1; then
    pnpm install --frozen-lockfile
    VITE_RELAY_API="" pnpm exec vite build --base=/
  elif command -v npm >/dev/null 2>&1; then
    npm install
    VITE_RELAY_API="" npx vite build --base=/
  else
    die "需要 pnpm 或 npm 来构建前端（或用 --skip-web 跳过）"
  fi
  mkdir -p "$WEB_DIR"
  cp -a "$REPO_DIR/web/dist/." "$WEB_DIR/"
  log "前端已安装: $WEB_DIR"
else
  log "[3/6] 跳过前端（--skip-web）"
fi

# ---------- 4. 初始化私有网关实例 ----------
if [ "$MODE" = "private" ]; then
  log "[4/6] 初始化私有网关实例..."

  # 安全校验：目录必须 0700
  mkdir -p "$DATA_DIR"
  chmod 0700 "$DATA_DIR"
  cp -a "$REPO_DIR/config/i18n" "$DATA_DIR/" 2>/dev/null || true

  # gateway.toml：端口 / 数据路径 / 风控（私有无 portal）
  cat > "$DATA_DIR/gateway.toml" <<EOF
[server]
bind = "0.0.0.0:$PORT"
public_url = "http://127.0.0.1:$PORT"
portal_verify_url = "http://127.0.0.1:1/disabled"
admin_key_env = "LILYCO_RELAY_UNUSED_ADMIN"

[storage]
db_path = "$DATA_DIR/personal.db"
i18n_dir = "$DATA_DIR/i18n"
models_file = "$DATA_DIR/models.toml"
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
EOF

  # models.toml：默认一个免费渠道 + 模型；编辑后可加更多
  cat > "$DATA_DIR/models.toml" <<EOF
[[channels]]
id = "upstream-hub"
provider = "openai_compat"
base_url = "${HUB_URL:-http://127.0.0.1:57900/v1}"
api_key_env = "$HUB_KEY_ENV"
weight = 100
enabled = true

[[models]]
id = "$MODEL_ID"
channel_id = "upstream-hub"
upstream_model = "$UPSTREAM_MODEL"
input_per_m = 0
output_per_m = 0
allow_free = true
capabilities = ["tools", "json_schema"]
EOF

  # relay.env：显式开关（可编辑）
  ENV_FILE="$DATA_DIR/relay.env"
  {
    echo "# 上游凭据（请妥善保管，文件权限 0600）"
    [ -n "$HUB_KEY" ] && echo "$HUB_KEY_ENV=$HUB_KEY"
    echo "RELAY_PRIVATE_ALLOW_LAN=$ALLOW_LAN"
    echo "RELAY_PRIVATE_FIXED_KEY=${API_KEY:-}"
    echo "RELAY_PRIVATE_ALLOW_ALL_MODELS=1"
    echo "RELAY_MODEL_ALIAS_BARE_ID=$BARE_ID_ALIAS"
    echo "RELAY_MODEL_SYNC_LIMIT=$MODEL_SYNC_LIMIT"
    [ "$SKIP_WEB" = "0" ] && echo "RELAY_WEB_DIR=$WEB_DIR"
  } > "$ENV_FILE"
  chmod 0600 "$ENV_FILE"

  # --init-private 要求：DB/key 不存在、目录 0700、上游 key 已设置
  if [ -z "$HUB_KEY" ]; then
    warn "未提供 --hub-key；请先编辑 $ENV_FILE 设置 $HUB_KEY_ENV，再手动执行："
    warn "  $BIN_DIR/$BIN_NAME --init-private $DATA_DIR"
  else
    set -a; . "$ENV_FILE"; set +a
    "$BIN_DIR/$BIN_NAME" --init-private "$DATA_DIR"
    chmod 0600 "$DATA_DIR/api-key"
    if [ -n "$API_KEY" ]; then
      log "固定 API Key 已写入: $DATA_DIR/api-key"
    else
      log "随机 API Key 已生成: $DATA_DIR/api-key（cat 查看）"
    fi
  fi
else
  log "[4/6] public 模式：跳过私有实例初始化（用 config/gateway.toml + RELAY_CONFIG）"
fi

# ---------- 5. 安装服务 ----------
if [ "$SKIP_SERVICE" = "0" ]; then
  log "[5/6] 安装自启动服务..."
  if [ "$OS" = "Linux" ] && command -v systemctl >/dev/null 2>&1; then
    if [ "$SYSTEM_UNIT" = "1" ]; then
      UNIT_DIR="/etc/systemd/system"
      UNIT_PATH="$UNIT_DIR/$SERVICE_NAME.service"
      RUN_USER="${SUDO_USER:-$(id -un)}"
      DATA_OWNER="$RUN_USER"
    else
      UNIT_DIR="$HOME/.config/systemd/user"
      mkdir -p "$UNIT_DIR"
      UNIT_PATH="$UNIT_DIR/$SERVICE_NAME.service"
      DATA_OWNER="$(id -un)"
      systemctl --user enable-linger "$DATA_OWNER" 2>/dev/null || log "提示：运行 'loginctl enable-linger $DATA_OWNER' 以常驻服务" || true
    fi

    if [ "$MODE" = "private" ]; then
      EXEC_START="$BIN_DIR/$BIN_NAME --private $DATA_DIR"
      WORK_DIR="$DATA_DIR"
      ENV_LINE="EnvironmentFile=$DATA_DIR/relay.env"
    else
      EXEC_START="$BIN_DIR/$BIN_NAME"
      WORK_DIR="$REPO_DIR"
      ENV_LINE=""
    fi
    cat > "$UNIT_PATH" <<EOF
[Unit]
Description=lilyco-relay ($MODE, :$PORT)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
WorkingDirectory=$WORK_DIR
$ENV_LINE
ExecStart=$EXEC_START
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF
    if [ "$SYSTEM_UNIT" = "1" ]; then
      sed -i 's/WantedBy=default.target/WantedBy=multi-user.target/' "$UNIT_PATH"
      systemctl daemon-reload
      systemctl enable --now "$SERVICE_NAME.service"
    else
      systemctl --user daemon-reload
      systemctl --user enable --now "$SERVICE_NAME.service"
    fi
    log "服务已安装并启动: $SERVICE_NAME.service"
  else
    warn "非 systemd 环境（macOS / 无 systemctl）：未安装服务。"
    warn "前台运行示例："
    warn "  set -a; . $DATA_DIR/relay.env; set +a; $BIN_DIR/$BIN_NAME --private $DATA_DIR"
    warn "macOS 可用 launchd：见 docs/GETTING_STARTED.md。"
  fi
else
  log "[5/6] 跳过服务安装（--skip-service）"
fi

# ---------- 6. 健康检查 ----------
log "[6/6] 健康检查..."
sleep 3
HEALTH_URL="http://127.0.0.1:$PORT/api/v1/health"
if curl -fsS -m 10 "$HEALTH_URL" >/tmp/lilyco-relay-health.json 2>/dev/null; then
  log "健康检查通过: $HEALTH_URL"
  cat /tmp/lilyco-relay-health.json; echo
else
  warn "健康检查未通过。请检查服务日志："
  if [ "$SYSTEM_UNIT" = "1" ]; then
    warn "  journalctl -u $SERVICE_NAME.service -n 50"
  else
    warn "  journalctl --user -u $SERVICE_NAME.service -n 50"
  fi
fi

echo
log "========== 安装完成 =========="
echo "  源码:     $REPO_DIR"
echo "  二进制:   $BIN_DIR/$BIN_NAME"
echo "  实例:     $DATA_DIR"
[ "$SKIP_WEB" = "0" ] && echo "  前端:     $WEB_DIR"
echo "  页面:     http://<本机IP>:$PORT/"
echo "  API Base: http://<本机IP>:$PORT/v1"
echo "  Key:      $([ "$MODE" = "private" ] && echo "cat $DATA_DIR/api-key" || echo '见 config/gateway.toml')"
echo
echo "更多用法与集成示例见: $REPO_DIR/docs/GETTING_STARTED.md"
