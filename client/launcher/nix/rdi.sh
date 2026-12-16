#!/bin/sh
# RDI启动程序（Linux/macOS）
# 用法：sh rdi.sh [--retry-migration] [--debug] [--app-logs] [--solid-window]
set -eu

OFFICIAL_URL="https://rdi.calebxzhou.cn:65331"
# RDI_DEBUG_URL points --debug at another test server.
DEBUG_URL="${RDI_DEBUG_URL:-http://127.0.0.1:65231}"
LOCK_DIR=".rdi-update.lock"
JAVA_HOME_FILE=".rdi-java"

info() { printf '%s\n' "$*"; }
warn() { printf '警告：%s\n' "$*" >&2; }
die() {
    printf '错误：%s\n' "$*" >&2
    exit 1
}

RETRY=false
DEBUG=false
APP_LOGS=false
SOLID_WINDOW=false
for argument in "$@"; do
    case "$argument" in
        --legacy | --no-update | --select-java | --jvmArg=*) continue ;;
        --retry-migration) RETRY=true ;;
        --debug) DEBUG=true ;;
        --app-logs) APP_LOGS=true ;;
        --solid-window) SOLID_WINDOW=true ;;
        -h | --help)
            sed -n '2,3p' "$0"
            exit 0
            ;;
        *) die "未知参数：${argument}（可用参数见sh rdi.sh --help）" ;;
    esac
done

# Run from the script's own directory, so user.dir matches the Windows launcher.
if [ -n "${RDI_DEBUG_URL:-}" ] && [ "$DEBUG" = false ]; then
    warn "设置了RDI_DEBUG_URL，但没有使用--debug，将连接正式服务器"
fi

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
SCRIPT="${ROOT}/$(basename -- "$0")"
cd "$ROOT"

# ---------- 依赖与平台 ----------

# Exit status 0 when version $1 >= $2 (dotted numbers).
version_at_least() {
    awk -v a="$1" -v b="$2" 'BEGIN {
        n = split(a, x, "."); m = split(b, y, ".")
        for (i = 1; i <= (n > m ? n : m); i++) {
            if ((x[i] + 0) > (y[i] + 0)) exit 0
            if ((x[i] + 0) < (y[i] + 0)) exit 1
        }
        exit 0
    }'
}

detect_platform() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os/$arch" in
        Linux/x86_64 | Linux/amd64)
            PLATFORM=linux-x64
            ;;
        Darwin/arm64)
            PLATFORM=macos-arm64
            ;;
        Darwin/x86_64)
            # A terminal running under Rosetta still reports x86_64 on Apple Silicon.
            if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
                PLATFORM=macos-arm64
            else
                die "不支持Intel芯片的Mac，RDI只支持Apple Silicon（M系列芯片）的Mac"
            fi
            ;;
        *) die "不支持的系统：${os} ${arch}。RDI支持Windows x64、Linux x64和Apple Silicon的Mac" ;;
    esac

    # FFmpeg natives need these system versions.
    if [ "$PLATFORM" = macos-arm64 ]; then
        mac_version=$(sw_vers -productVersion 2>/dev/null || echo 0)
        version_at_least "$mac_version" 15 || die "需要macOS 15或更高版本（当前${mac_version}），请先升级系统"
    else
        glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')
        [ -n "$glibc" ] || die "不支持非glibc的Linux发行版（如Alpine），请使用Ubuntu、Debian、Fedora、Arch等"
        version_at_least "$glibc" 2.35 ||
            die "系统版本过旧（glibc ${glibc}），需要Ubuntu 22.04、Debian 12、Fedora 36或更新的发行版"
    fi
}

detect_platform

if [ "$PLATFORM" = macos-arm64 ]; then
    # Browsers mark downloaded files as quarantined; the scripts themselves must not stay blocked.
    # After one run from Terminal, RDI.command opens with a double-click without a Gatekeeper prompt.
    for file in "$SCRIPT" "${ROOT}/RDI.command"; do
        xattr -d com.apple.quarantine "$file" 2>/dev/null || true
    done
fi

# 已安装时不需要下载和校验工具。
prepare_download() {
    if command -v curl >/dev/null 2>&1; then
        HTTP_TOOL=curl
    elif command -v wget >/dev/null 2>&1; then
        HTTP_TOOL=wget
    else
        die "缺少curl或wget，请先安装其中一个（例如sudo apt install curl）"
    fi
    if command -v sha1sum >/dev/null 2>&1; then
        SHA1_TOOL=sha1sum
    elif command -v shasum >/dev/null 2>&1; then
        SHA1_TOOL=shasum
    else
        die "缺少sha1sum或shasum，请先安装coreutils"
    fi
    if [ "$HTTP_TOOL" = wget ] && wget --help 2>&1 | grep -q -- '--show-progress'; then
        WGET_PROGRESS="--show-progress"
    else
        WGET_PROGRESS=""
    fi
}

# Prints the body of URL $1; fails on HTTP errors. $2 is the timeout in seconds.
http_text() {
    if [ "$HTTP_TOOL" = curl ]; then
        curl -fsSL --connect-timeout 10 --max-time "${2:-30}" "$1"
    else
        wget -q -T "${2:-30}" -O - "$1"
    fi
}

# Downloads URL $1 to file $2 with a progress bar.
http_download() {
    if [ "$HTTP_TOOL" = curl ]; then
        curl -fL --connect-timeout 10 --progress-bar -o "$2" "$1"
    elif [ -n "$WGET_PROGRESS" ]; then
        wget -q "$WGET_PROGRESS" -T 30 -O "$2" "$1"
    else
        wget -q -T 30 -O "$2" "$1"
    fi
}

sha1_of() {
    if [ "$SHA1_TOOL" = sha1sum ]; then
        sha1sum -- "$1" | awk '{print $1}'
    else
        shasum -a 1 -- "$1" | awk '{print $1}'
    fi
}

# ---------- 更新锁 ----------

LOCK_HELD=false
release_lock() {
    if [ "$LOCK_HELD" = true ]; then
        rm -rf "$LOCK_DIR"
        LOCK_HELD=false
    fi
}

acquire_lock() {
    if ! mkdir "$LOCK_DIR" 2>/dev/null; then
        owner=$(cat "$LOCK_DIR/pid" 2>/dev/null || echo "")
        if [ -n "$owner" ] && kill -0 "$owner" 2>/dev/null; then
            die "另一个启动程序正在更新，请等它完成后再启动"
        fi
        # The owner died without cleaning up.
        rm -rf "$LOCK_DIR"
        mkdir "$LOCK_DIR" 2>/dev/null || die "无法创建更新锁${LOCK_DIR}"
    fi
    LOCK_HELD=true
    echo "$$" >"$LOCK_DIR/pid"
}

trap 'release_lock' EXIT
trap 'release_lock; exit 130' INT
trap 'release_lock; exit 143' TERM

update_script() {
    if [ "${RDI_SCRIPT_UPDATED:-}" = 1 ]; then return 0; fi
    local_hash=$(sha1_of "$SCRIPT")
    url="$SERVER_URL/update/script/$PLATFORM"
    remote_hash=$(http_text "$url/hash" 10 2>/dev/null | tr -d '[:space:]' || true)
    printf '%s' "$remote_hash" | grep -Eq '^[0-9a-f]{40}$' || return 0
    if [ "$remote_hash" = "$local_hash" ]; then return 0; fi
    info "正在更新启动脚本"
    if http_text "$url" 30 >"$LOCK_DIR/rdi.sh" 2>/dev/null &&
        [ "$(sha1_of "$LOCK_DIR/rdi.sh")" = "$remote_hash" ]; then
        chmod 755 "$LOCK_DIR/rdi.sh"
        mv "$LOCK_DIR/rdi.sh" "$SCRIPT"
        release_lock
        export RDI_SCRIPT_UPDATED=1
        exec sh "$SCRIPT" "$@"
    fi
    warn "启动脚本更新失败，继续使用当前版本"
}

# The first install uses a pinned portable archive. Later updates belong to start.
case "$PLATFORM" in
    linux-x64) BOOTSTRAP_SHA=842c2a5d8934fd46fe9e865a45c38ef63b8a2632e99e455d98b3ca9eacdf1102 ;;
    macos-arm64) BOOTSTRAP_SHA=50f44c118bf0b27308ae2c165e123b24e208339bee8e78ac6bd43e31f6edce17 ;;
esac

install_launcher() {
    # Never replace an unrelated file, even a dangling link.
    for entry in start runtime; do
        if [ -e "$entry" ] || [ -L "$entry" ]; then
            warn "已有${entry}，保留原文件"
            return 1
        fi
    done
    archive="$LOCK_DIR/portable.tar.gz"
    stage="$LOCK_DIR/rdi"
    info "正在下载新版RDI启动器"
    http_download "$SERVER_URL/update2/$PLATFORM/bootstrap/$BOOTSTRAP_SHA" "$archive" || return 1
    if command -v sha256sum >/dev/null 2>&1; then
        checksum=$(sha256sum "$archive") || return 1
    else
        checksum=$(shasum -a 256 "$archive") || return 1
    fi
    if [ "${checksum%% *}" != "$BOOTSTRAP_SHA" ]; then
        warn "新版启动器下载校验失败"
        return 1
    fi
    info "正在检查新版启动器"
    tar -xzf "$archive" -C "$LOCK_DIR" || return 1
    "$stage/start" --self-check --require-runtime || return 1
    # Commit the whole tree first. A power loss between renames leaves a resumable install.
    mv "$stage/start" "$stage/runtime/.n4-start" || return 1
    printf "%s\n" "$BOOTSTRAP_SHA" >"$stage/runtime/.n4-pending" || return 1
    cp "$stage/runtime/.n4-pending" "$stage/runtime/.n4-installed" || return 1
    mv "$stage/runtime" runtime || return 1
}

launch_new() {
    if [ ! -f runtime/.n4-pending ]; then
        if [ ! -f start ] || [ ! -x start ]; then die "启动文件start缺失或不可执行，请检查安装目录"; fi
        release_lock
        if [ "$APP_LOGS" = true ]; then exec ./start "$@"; fi
        nohup ./start "$@" </dev/null >/dev/null 2>&1 &
        exit 0
    fi
    if [ -f runtime/.n4-start ]; then
        [ ! -e start ] && [ ! -L start ] || return 1
        mv runtime/.n4-start start || return 1
    fi
    [ -f start ] && [ -x start ] || return 1
    # Mark before launch so an interrupted first run cannot cause a crash loop.
    [ ! -e runtime/.n4-attempted ] || return 1
    touch runtime/.n4-attempted || return 1
    info "正在首次启动新版RDI"
    nohup ./start "$@" </dev/null >/dev/null 2>&1 &
    pid=$!
    elapsed=0
    # The GPU process can exit successfully and hand off to a software renderer.
    # Check the new log, not just the first PID.
    while [ "$elapsed" -lt 60 ]; do
        sleep 1
        elapsed=$((elapsed + 1))
        if [ -n "$(find logs/launcher.log -newer runtime/.n4-attempted -print 2>/dev/null)" ] &&
            grep -q ' INFO First frame' logs/launcher.log 2>/dev/null; then
            rm -f runtime/.n4-attempted runtime/.n4-pending || die "无法记录升级结果"
            info "升级完成"
            exit 0
        fi
        if [ "$elapsed" -ge 5 ] && ! kill -0 "$pid" 2>/dev/null; then
            if ! grep -q 'starting again in' logs/launcher.log logs/launcher.1.log 2>/dev/null; then
                wait "$pid" || true
                return 1
            fi
        fi
    done
    die "启动超时，请查看logs/launcher.log，退出后可用--retry-migration重试"
}


acquire_lock
SERVER_URL="$OFFICIAL_URL"
if [ "$DEBUG" = true ]; then
    SERVER_URL="$DEBUG_URL"
    export RDI_PROTO_SERVER="$DEBUG_URL"
fi
if [ -L runtime ] || [ -L start ]; then die "启动器路径是符号链接，请检查安装目录"; fi
if [ ! -f runtime/installed.json ] && [ ! -f runtime/.n4-pending ]; then
    prepare_download
    update_script "$@"
    install_launcher || die "安装失败，请检查网络和安装目录后重试"
fi
if [ "$RETRY" = true ] && [ -f runtime/.n4-pending ]; then
    rm -f runtime/.n4-attempted || die "无法重试升级"
fi
saved_java=${RDI_JAVA_HOME:-}
if [ -z "$saved_java" ] && [ -f "$JAVA_HOME_FILE" ]; then
    saved_java=$(head -n 1 "$JAVA_HOME_FILE")
fi
if [ -n "$saved_java" ] && [ -x "$saved_java/bin/java" ]; then
    export JAVA_HOME="$saved_java"
fi
set --
if [ "$SOLID_WINDOW" = true ]; then set -- --solid-window; fi
launch_new "$@" || die "启动失败，请查看logs/launcher.log，退出后可用sh rdi.sh --retry-migration重试"
