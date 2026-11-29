#!/usr/bin/env bash
set -euo pipefail

# Prevent running the entire script as root/sudo to avoid installing into /root
if [ "$(id -u)" -eq 0 ]; then
    printf '[ERROR] Do not run this script as root or with sudo.\n' >&2
    printf '        Run it as your normal user; sudo will be requested when needed.\n' >&2
    exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CORE_DIR="$SCRIPT_DIR/core"
LUA_SRC="$SCRIPT_DIR/adapters/micro/litesense.lua"

BIN_DIR="$HOME/.local/bin"
BIN_DEST="$BIN_DIR/litesense"
MICRO_PLUG_DIR="$HOME/.config/micro/plug/litesense"

PACMAN_UPGRADED=0

info() { printf '[INFO] %s\n' "$*"; }
ok()   { printf '[OK] %s\n' "$*"; }
err()  { printf '[ERROR] %s\n' "$*" >&2; exit 1; }

run_root() {
    if command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    elif command -v doas >/dev/null 2>&1; then
        doas "$@"
    else
        err "Root privileges (sudo/doas) are required: $*"
    fi
}

detect_pm() {
    for pm in apt-get pacman dnf zypper apk xbps-install; do
        if command -v "$pm" >/dev/null 2>&1; then
            printf '%s\n' "$pm"
            return 0
        fi
    done
    return 1
}

has_compiler() {
    command -v cc >/dev/null 2>&1 ||
    command -v gcc >/dev/null 2>&1 ||
    command -v clang >/dev/null 2>&1
}

# Arch Linux does not support partial upgrades.
# Perform one full upgrade, then reuse the synchronized database.
pacman_install() {
    if [ "$PACMAN_UPGRADED" -eq 0 ]; then
        info "Arch Linux requires a full system upgrade before installing packages."
        info "Review pacman's transaction before confirming."

        run_root pacman -Syu --needed "$@"
        PACMAN_UPGRADED=1
    else
        run_root pacman -S --needed "$@"
    fi
}

install_build_deps() {
    local pm
    pm="$(detect_pm)" || err \
        "No supported package manager found. Install a C compiler and curl manually."

    info "Installing build dependencies via $pm..."

    local pkgs=()
    case "$pm" in
        apt-get)      pkgs=(build-essential) ;;
        pacman)       pkgs=(base-devel) ;;
        dnf|zypper)   pkgs=(gcc gcc-c++ make) ;;
        apk)          pkgs=(build-base) ;;
        xbps-install) pkgs=(base-devel) ;;
    esac

    # Only install curl if missing to avoid curl vs curl-minimal conflicts on dnf-based distros
    if ! command -v curl >/dev/null 2>&1; then
        pkgs+=(curl)
    fi

    case "$pm" in
        apt-get)
            run_root apt-get update
            run_root apt-get install -y "${pkgs[@]}"
            ;;
        pacman)
            pacman_install "${pkgs[@]}"
            ;;
        dnf)
            run_root dnf install -y "${pkgs[@]}"
            ;;
        zypper)
            run_root zypper --non-interactive install "${pkgs[@]}"
            ;;
        apk)
            run_root apk add --no-cache "${pkgs[@]}"
            ;;
        xbps-install)
            run_root xbps-install -Sy "${pkgs[@]}"
            ;;
    esac
}

install_micro() {
    local pm
    pm="$(detect_pm)" || err \
        "Micro not found and no supported package manager is available. Install Micro manually."

    info "Micro editor not found. Installing via $pm..."

    case "$pm" in
        apt-get)
            run_root apt-get update
            run_root apt-get install -y micro
            ;;
        pacman)
            pacman_install micro
            ;;
        dnf)
            run_root dnf install -y micro
            ;;
        zypper)
            run_root zypper --non-interactive install micro-editor
            ;;
        apk)
            run_root apk add --no-cache micro
            ;;
        xbps-install)
            run_root xbps-install -Sy micro
            ;;
    esac
}

install_rustup() {
    info "Rust (cargo) not found. Installing via rustup..."

    (
        local installer
        installer="$(mktemp)"
        trap 'rm -f "$installer"' EXIT

        curl --proto '=https' --tlsv1.2 -sSf \
            https://sh.rustup.rs -o "$installer"

        sh "$installer" -y
    )

    if [ -f "$HOME/.cargo/env" ]; then
        # shellcheck disable=SC1091
        source "$HOME/.cargo/env"
    fi

    command -v cargo >/dev/null 2>&1 ||
        err "Rust installation failed. Cargo not found."
}

# 1. Validate project structure before modifying the system.
[ -d "$CORE_DIR" ] ||
    err "Core directory not found: $CORE_DIR"

[ -f "$CORE_DIR/Cargo.toml" ] ||
    err "Cargo.toml not found."

[ -f "$CORE_DIR/Cargo.lock" ] ||
    err "Cargo.lock not found. Commit the lockfile before installation."

[ -f "$LUA_SRC" ] ||
    err "Micro plugin not found: $LUA_SRC"

# 2. Ensure build dependencies.
if ! has_compiler || ! command -v curl >/dev/null 2>&1; then
    install_build_deps
fi

# 3. Ensure Rust toolchain.
if [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
fi

if ! command -v cargo >/dev/null 2>&1; then
    install_rustup
fi

# 4. Ensure Micro editor.
if ! command -v micro >/dev/null 2>&1 &&
   [ ! -x "$BIN_DIR/micro" ]; then
    install_micro
fi

if ! command -v micro >/dev/null 2>&1 &&
   [ ! -x "$BIN_DIR/micro" ]; then
    err "Micro installation failed."
fi

# 5. Build LiteSense core.
info "Building LiteSense core (release)..."

(
    cd "$CORE_DIR"
    cargo build --release --locked
)

BUILD_BIN="$CORE_DIR/target/release/litesense"

[ -x "$BUILD_BIN" ] ||
    err "Build succeeded but executable was not found: $BUILD_BIN"

# 6. Install binary and Micro plugin.
mkdir -p "$BIN_DIR" "$MICRO_PLUG_DIR"

# Use install -m 755 instead of cp + chmod to avoid "Text file busy" if litesense is running
install -m 755 "$BUILD_BIN" "$BIN_DEST"
install -m 644 "$LUA_SRC" "$MICRO_PLUG_DIR/litesense.lua"

# 7. Configure PATH.
PATH_LINE='export PATH="$HOME/.local/bin:$PATH"'

for rc in "$HOME/.bashrc" "$HOME/.zshrc" "$HOME/.profile"; do
    if [ -f "$rc" ] && ! grep -Fq '.local/bin' "$rc"; then
        printf '\n%s\n' "$PATH_LINE" >> "$rc"
        info "Updated PATH in $rc"
    fi
done

# 8. Smoke test.
TEST_INPUT=$(cat <<'JSON'
{"id":1,"cmd":"update","file":"test.py","content":"def hello():\n    pass\nhe"}
{"id":2,"cmd":"complete","file":"test.py","line":2,"col":2}
{"id":3,"cmd":"shutdown"}
JSON
)

if ! TEST_OUT="$(printf '%s\n' "$TEST_INPUT" | "$BIN_DEST" 2>&1)"; then
    err "Smoke test crashed. Output: $TEST_OUT"
fi

if [[ "$TEST_OUT" != *'"hello"'* ]]; then
    err "Smoke test failed. Output: $TEST_OUT"
fi

# 9. Installation summary.
ok "LiteSense installation complete."

echo "  Binary : $BIN_DEST"
echo "  Plugin : $MICRO_PLUG_DIR/litesense.lua"
echo ""
echo "Try it out:"
echo "  micro test.py"
echo ""
echo "If litesense is not found, restart your shell or reload PATH:"
echo '  export PATH="$HOME/.local/bin:$PATH"'
