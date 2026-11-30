#!/usr/bin/env bash
# Install LookinGlass for the current user (no root needed):
#   ~/.local/bin/lookinglass
#   ~/.local/share/applications/lookinglass.desktop   (app menu / KRunner)
#   ~/.local/share/icons/hicolor/scalable/apps/lookinglass.svg
#
#   ./install.sh                         build + install (reuses saved launch args)
#   ./install.sh --args "--fullscreen"   set fixed menu-entry arguments ("" = none, the default)
#   ./install.sh --with-shaders          also fetch RetroArch slang shaders (~130 MB, GPL)
#   ./install.sh --uninstall
set -euo pipefail
cd "$(dirname "$0")"

BIN_DIR="${XDG_BIN_HOME:-$HOME/.local/bin}"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
CONF="${XDG_CONFIG_HOME:-$HOME/.config}/lookinglass"
APPS="$DATA/applications"
ICONS="$DATA/icons/hicolor/scalable/apps"
ARGS_FILE="$CONF/launch-args"

refresh() {
    command -v update-desktop-database >/dev/null && update-desktop-database -q "$APPS" || true
    command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
    # KDE: make every KIconLoader (Plasma shell, KWin title bars) drop its
    # in-memory icon cache, so a changed icon shows without restarting them.
    rm -f "${XDG_CACHE_HOME:-$HOME/.cache}/icon-cache.kcache"
    command -v dbus-send >/dev/null && dbus-send --session --type=signal /KIconLoader \
        org.kde.KIconLoader.iconChanged int32:0 2>/dev/null || true
}

if [[ "${1:-}" == "--uninstall" ]]; then
    rm -fv "$BIN_DIR/lookinglass" "$APPS/lookinglass.desktop" "$ICONS/lookinglass.svg"
    refresh
    echo "Uninstalled (settings in $CONF kept)."
    exit 0
fi

if [[ "${1:-}" == "--with-shaders" ]]; then
    SH="$DATA/lookinglass/slang-shaders"
    if [[ -d "$SH/.git" ]]; then
        git -C "$SH" pull --ff-only -q && echo "Updated shaders in $SH"
    else
        mkdir -p "$DATA/lookinglass"
        git clone --depth 1 -q https://github.com/libretro/slang-shaders.git "$SH" && echo "Shaders installed in $SH"
    fi
    shift
fi

if [[ "${1:-}" == "--args" ]]; then
    mkdir -p "$CONF"
    printf '%s\n' "${2-}" > "$ARGS_FILE"
fi
# No arguments by default: the app decides where to open from its own
# Settings ▸ When LookinGlass opens. Command-line flags override that.
ARGS=""
[[ -f "$ARGS_FILE" ]] && ARGS="$(<"$ARGS_FILE")"

cargo build --release

install -Dm755 target/release/lookinglass "$BIN_DIR/lookinglass"
install -Dm644 packaging/lookinglass.svg "$ICONS/lookinglass.svg"
mkdir -p "$APPS"
sed -e "s|@BIN@|$BIN_DIR/lookinglass|g" -e "s|@ARGS@|$ARGS|g" -e "s| *$||" \
    packaging/lookinglass.desktop.in > "$APPS/lookinglass.desktop"
command -v desktop-file-validate >/dev/null && desktop-file-validate "$APPS/lookinglass.desktop"
refresh

echo "Installed LookinGlass -> $BIN_DIR/lookinglass"
echo "Menu entry runs: lookinglass ${ARGS:-(no flags: uses Settings > When LookinGlass opens)}"
