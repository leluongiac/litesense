#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CORE_DIR="$SCRIPT_DIR/core"
LUA_SRC="$SCRIPT_DIR/adapters/micro/litesense.lua"

BIN_DIR="$HOME/.local/bin"
BIN_DEST="$BIN_DIR/litesense"
MICRO_PLUG_DIR="$HOME/.config/micro/plug/litesense"

info() { printf '[INFO] %s\n' "$*"; }
ok()   { printf '[OK] %s\n' "$*"; }
err()  { printf '[ERROR] %s\n' "$*" >&2; exit 1; }

run_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    elif command -v doas >/dev/null 2>&1; then
        doas "$@"
    else
        err "Root privileges (sudo/doas) are required to run: $*"
    fi
}

detect_pm() {
    for pm in apt-get pacman dnf zypper apk xbps-install; do
        if command -v "$pm" >/dev/null 2>&1; then
            echo "$pm"
            return 0
        fi
    done
    return 1
}

install_build_deps() {
    local pm
    pm="$(detect_pm)" || err "No supported package manager found. Please install a C compiler (gcc/clang) and curl manually."

    info "Installing build dependencies (C compiler and curl) via $pm..."
    case "$pm" in
        apt-get)
            run_root apt-get update
            run_root apt-get install -y build-essential curl
            ;;
        pacman)
            run_root pacman -Sy --noconfirm --needed base-devel curl
            ;;
        dnf)
            run_root dnf install -y gcc gcc-c++ make curl
            ;;
        zypper)
            run_root zypper --non-interactive install gcc gcc-c++ make curl
            ;;
        apk)
            run_root apk add --no-cache build-base curl
            ;;
        xbps-install)
            run_root xbps-install -Sy base-devel curl
            ;;
    esac
}

install_micro() {
    local pm
    pm="$(detect_pm || true)"
    info "Micro editor not found. Installing automatically..."

    if [ -n "$pm" ]; then
        case "$pm" in
            apt-get)      run_root apt-get install -y micro && return 0 ;;
            pacman)       run_root pacman -Sy --noconfirm --needed micro && return 0 ;;
            dnf)          run_root dnf install -y micro && return 0 || true ;;
            zypper)       run_root zypper --non-interactive install micro && return 0 || true ;;
            apk)          run_root apk add --no-cache micro && return 0 ;;
            xbps-install) run_root xbps-install -Sy micro && return 0 ;;
        esac
    fi

    # Fallback: download official static binary if not available in distro repos
    mkdir -p "$BIN_DIR"
    (cd "$BIN_DIR" && curl -fsSL https://getmic.ro | sh)
}

# 1. Ensure C compiler & curl are available (required for building tree-sitter)
if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 || ! command -v curl >/dev/null 2>&1; then
    install_build_deps
fi

# 2. Ensure Rust toolchain (cargo) is available
if [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
fi

if ! command -v cargo >/dev/null 2>&1; then
    info "Rust (cargo) not found. Installing via rustup..."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
fi

# 3. Ensure Micro editor is installed
if ! command -v micro >/dev/null 2>&1 && [ ! -x "$BIN_DIR/micro" ]; then
    install_micro
fi

# 4. Build LiteSense core
[ -d "$CORE_DIR" ] || err "Core directory not found: $CORE_DIR"
[ -f "$LUA_SRC" ]  || err "Micro plugin not found: $LUA_SRC"

info "Building LiteSense core (release)..."
(cd "$CORE_DIR" && cargo build --release)

# 5. Install binary and Micro plugin
mkdir -p "$BIN_DIR"
cp "$CORE_DIR/target/release/litesense" "$BIN_DEST"
chmod +x "$BIN_DEST"

mkdir -p "$MICRO_PLUG_DIR"
cp "$LUA_SRC" "$MICRO_PLUG_DIR/litesense.lua"

# Add ~/.local/bin to shell PATH if not already present
for rc in "$HOME/.bashrc" "$HOME/.zshrc"; do
    if [ -f "$rc" ] && ! grep -q '\.local/bin' "$rc"; then
        printf '\nexport PATH="$HOME/.local/bin:$PATH"\n' >> "$rc"
    fi
done

# 6. Smoke test
TEST_OUT="$(printf '{"id":1,"cmd":"update","file":"test.py","content":"def hello():\\n    pass\\nhe"}\n{"id":2,"cmd":"complete","file":"test.py","line":2,"col":2}\n{"id":3,"cmd":"shutdown"}\n' | "$BIN_DEST")"
if ! printf '%s' "$TEST_OUT" | grep -q '"hello"'; then
    err "Smoke test failed. Output: $TEST_OUT"
fi

ok "LiteSense installation complete."
echo "  Binary : $BIN_DEST"
echo "  Plugin : $MICRO_PLUG_DIR/litesense.lua"
echo ""
echo "Try it out:"
echo "  micro test.py"
