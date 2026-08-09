#!/usr/bin/env bash
# RmioBot 单向管理脚本：只管理 Rust 进程，不操作或回滚 Python Bot。
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$ROOT_DIR/target/release/rmiobot"
PID_FILE="$ROOT_DIR/data/rmiobot.pid"
LOG_DIR="$ROOT_DIR/logs"
LOG_FILE="$LOG_DIR/rmiobot.log"
HEALTH_URL="${RMIOBOT_HEALTH_URL:-http://127.0.0.1:8080/health}"
PYTHON_ROOT="$(cd "$ROOT_DIR/../gemini_tg_bot" 2>/dev/null && pwd || true)"
SYSTEMD_UNIT="rmiobot.service"
PRIVATE_ENV_FILE="${RMIOBOT_PRIVATE_ENV_FILE:-$ROOT_DIR/config/secrets.env}"

cd "$ROOT_DIR"
mkdir -p "$LOG_DIR" "$(dirname "$PID_FILE")"

usage() {
    cat <<'EOF'
用法: ./manage.sh <命令>

命令:
  up       一键构建 release，并启动或重启 Rust Bot
  start    启动现有 release 二进制
  stop     停止 Rust Bot
  restart  重启 Rust Bot（不重新构建）
  check    离线检查生产配置，不连接外部服务
  status   查看 Rust Bot 状态与健康检查
  logs     跟踪 Rust Bot 日志
EOF
}

read_pid() {
    [ -f "$PID_FILE" ] && tr -cd '0-9' <"$PID_FILE"
}

is_running() {
    if systemctl cat "$SYSTEMD_UNIT" >/dev/null 2>&1; then
        systemctl is-active --quiet "$SYSTEMD_UNIT"
        return
    fi
    local pid
    pid="$(read_pid || true)"
    [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null
}

use_systemd() {
    systemctl cat "$SYSTEMD_UNIT" >/dev/null 2>&1
}

python_bot_running() {
    [ -z "$PYTHON_ROOT" ] && return 1
    pgrep -f "$PYTHON_ROOT/.venv/bin/python3 .*main.py" >/dev/null 2>&1
}

check_config() {
    if use_systemd && [ -r "$PRIVATE_ENV_FILE" ]; then
        set -a
        # 该文件由 root:root 以 0600 管理，内容为 systemd EnvironmentFile 格式。
        # shellcheck disable=SC1090
        source "$PRIVATE_ENV_FILE"
        set +a
    fi
    "$BIN" --check-config
}

require_release_binary() {
    if [ ! -x "$BIN" ]; then
        echo "❌ 未找到 release 二进制，请先执行：./manage.sh up" >&2
        return 1
    fi
}

wait_healthy() {
    local attempt health_start_epoch health_now_epoch health_elapsed_sec
    if ! command -v curl >/dev/null 2>&1; then
        echo "❌ 未安装 curl，无法执行健康检查：$HEALTH_URL" >&2
        return 1
    fi

    # 启动初始化期间的连接失败/503 属于预期状态：静默重试，仅在最终失败时展示诊断。
    health_start_epoch="$(date +%s)"
    echo "⏳ 等待 Rust Bot 就绪……"
    for attempt in $(seq 1 30); do
        if curl --silent --fail --max-time 2 "$HEALTH_URL" >/dev/null 2>&1
        then
            health_now_epoch="$(date +%s)"
            health_elapsed_sec=$((health_now_epoch - health_start_epoch))
            echo "✅ Rust Bot 健康检查通过（${health_elapsed_sec} 秒）：$HEALTH_URL"
            return 0
        fi
        if ! is_running; then
            echo "❌ Rust Bot 进程已退出，请查看：$LOG_FILE" >&2
            return 1
        fi
        sleep 1
    done
    echo "⚠️ Rust Bot 仍在运行，但 30 秒内健康检查未通过；未执行回滚。" >&2
    echo "   最后一次健康响应：" >&2
    curl --silent --show-error --max-time 2 "$HEALTH_URL" >&2 || true
    echo >&2
    echo "   查看日志：./manage.sh logs" >&2
    return 1
}

start_bot() {
    require_release_binary
    if is_running; then
        echo "ℹ️ Rust Bot 已运行，PID=$(read_pid)"
        return 0
    fi
    if python_bot_running; then
        echo "❌ 检测到 Python GeminiBot 仍在运行；同一 Token 禁止并发启动。" >&2
        exit 1
    fi

    check_config
    if use_systemd; then
        systemctl start "$SYSTEMD_UNIT"
        echo "🚀 Rust Bot 已通过 systemd 启动，日志：journalctl -u $SYSTEMD_UNIT -f"
        wait_healthy
        return
    fi
    RUST_LOG="${RUST_LOG:-info,rmiobot=info}" \
        nohup "$BIN" >>"$LOG_FILE" 2>&1 &
    echo "$!" >"$PID_FILE"
    chmod 600 "$PID_FILE"
    echo "🚀 Rust Bot 已启动，PID=$(read_pid)，日志：$LOG_FILE"
    wait_healthy
}

stop_bot() {
    if use_systemd; then
        if systemctl is-active --quiet "$SYSTEMD_UNIT"; then
            systemctl stop "$SYSTEMD_UNIT"
            echo "✅ Rust Bot systemd 服务已停止"
        else
            echo "ℹ️ Rust Bot 未运行"
        fi
        return
    fi
    if ! is_running; then
        rm -f "$PID_FILE"
        echo "ℹ️ Rust Bot 未运行"
        return 0
    fi
    local pid
    pid="$(read_pid)"
    kill -TERM "$pid"
    for _ in $(seq 1 30); do
        if ! kill -0 "$pid" 2>/dev/null; then
            rm -f "$PID_FILE"
            echo "✅ Rust Bot 已停止"
            return 0
        fi
        sleep 1
    done
    echo "❌ Rust Bot 30 秒内未退出；未强制终止。" >&2
    return 1
}

status_bot() {
    if use_systemd; then
        systemctl --no-pager --full status "$SYSTEMD_UNIT" || true
        if command -v curl >/dev/null 2>&1 \
            && curl --silent --show-error --fail --max-time 2 "$HEALTH_URL"
        then
            echo
            return 0
        fi
        echo "⚠️ 健康检查未通过：$HEALTH_URL"
        return 1
    fi
    if is_running; then
        local pid
        pid="$(read_pid)"
        echo "✅ Rust Bot 运行中，PID=$pid"
        ps -p "$pid" -o pid,etime,%cpu,%mem,rss,cmd --no-headers || true
        if command -v curl >/dev/null 2>&1 \
            && curl --silent --show-error --fail --max-time 2 "$HEALTH_URL"
        then
            echo
        else
            echo "⚠️ 健康检查未通过：$HEALTH_URL"
        fi
    else
        echo "⏹ Rust Bot 未运行"
        return 1
    fi
}

command="${1:-}"
case "$command" in
    up)
        cargo build -p rmiobot-bin --release
        if is_running; then
            stop_bot
        fi
        start_bot
        ;;
    start)
        start_bot
        ;;
    stop)
        stop_bot
        ;;
    restart)
        # 先完成不会改变运行状态的预检，避免停服后才发现二进制或配置不可用。
        require_release_binary
        check_config
        stop_bot
        start_bot
        ;;
    check)
        check_config
        ;;
    status)
        status_bot
        ;;
    logs)
        if use_systemd; then
            journalctl -u "$SYSTEMD_UNIT" -n 100 -f
        else
            touch "$LOG_FILE"
            tail -n 100 -f "$LOG_FILE"
        fi
        ;;
    *)
        usage
        exit 1
        ;;
esac
