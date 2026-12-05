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
#   ./install.sh --service               install the controller bridge service (sudo)
#   ./install.sh --uninstall-service
#   ./install.sh --testing               build the testing build here and add a
#                                        "LookinGlass Testing" menu entry for it
#   ./install.sh --uninstall-testing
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

# Controller bridge (Input menu): a system service, so this part uses sudo.
if [[ "${1:-}" == "--service" ]]; then
    cargo build --release --bin lookinglass-pad
    GROUP="$(id -gn)"
    sudo install -Dm755 target/release/lookinglass-pad /usr/local/bin/lookinglass-pad
    sed -e "s|@GROUP@|$GROUP|g" -e "s|@REPO@|$PWD|g" packaging/lookinglass-pad.service.in \
        | sudo tee /etc/systemd/system/lookinglass-pad.service >/dev/null
    # Keep the console pairing made by tools/switch2_pair_test.py.
    if [[ -f "$CONF/switch2_bond.json" ]] && ! sudo test -f /var/lib/lookinglass-pad/bond.json; then
        sudo install -Dm600 "$CONF/switch2_bond.json" /var/lib/lookinglass-pad/bond.json
        echo "Copied the console pairing from $CONF/switch2_bond.json"
    fi
    sudo systemctl daemon-reload
    sudo systemctl enable lookinglass-pad.service
    sudo systemctl restart lookinglass-pad.service
    for _ in 1 2 3 4 5 6 7 8 9 10; do [[ -S /run/lookinglass/pad.sock ]] && break; sleep 0.3; done
    echo "Installed lookinglass-pad.service (group $GROUP controls it). It starts with the bridge off:"
    echo "  lookinglass-pad ctl enable    # or Input ▸ Send to console in LookinGlass"
    exit 0
fi
if [[ "${1:-}" == "--uninstall-service" ]]; then
    sudo systemctl disable --now lookinglass-pad.service || true
    sudo rm -fv /etc/systemd/system/lookinglass-pad.service /usr/local/bin/lookinglass-pad
    sudo systemctl daemon-reload
    echo "Removed the service (pairing kept in /var/lib/lookinglass-pad)."
    exit 0
fi

# Testing build (plain `cargo build`, own settings; see src/paths.rs): a menu
# entry that starts target/release/lookinglass from this checkout, so each
# `cargo build --release` updates what it runs. Nothing is copied.
if [[ "${1:-}" == "--testing" ]]; then
    env -u LOOKINGLASS_CHANNEL cargo build --release
    install -Dm644 packaging/lookinglass-testing.svg "$ICONS/lookinglass-testing.svg"
    mkdir -p "$APPS"
    # The file name matches the testing build's Wayland app id, so KDE
    # pairs the window with this entry and its icon.
    sed -e "s|@BIN@|$PWD/target/release/lookinglass|g" -e "s|@ARGS@||g" -e "s| *$||"         -e "s|^Name=LookinGlass$|Name=LookinGlass Testing|"         -e "s|^Comment=.*|Comment=Testing build from $PWD|"         -e "s|^Icon=lookinglass$|Icon=lookinglass-testing|"         -e "s|^StartupWMClass=lookinglass$|StartupWMClass=lookinglass-testing|"         packaging/lookinglass.desktop.in > "$APPS/lookinglass-testing.desktop"
    command -v desktop-file-validate >/dev/null && desktop-file-validate "$APPS/lookinglass-testing.desktop"
    refresh
    echo "Menu entry: LookinGlass Testing -> $PWD/target/release/lookinglass"
    exit 0
fi
if [[ "${1:-}" == "--uninstall-testing" ]]; then
    rm -fv "$APPS/lookinglass-testing.desktop" "$ICONS/lookinglass-testing.svg"
    refresh
    echo "Removed the LookinGlass Testing menu entry (settings kept)."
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
# Settings ▸ On launch. Command-line flags override that.
ARGS=""
[[ -f "$ARGS_FILE" ]] && ARGS="$(<"$ARGS_FILE")"

# The normal (stable) app, built in its own target dir so the testing build
# in target/release (plain `cargo build`) stays as it is. See src/paths.rs.
LOOKINGLASS_CHANNEL=stable cargo build --release --target-dir target/stable

install -Dm755 target/stable/release/lookinglass "$BIN_DIR/lookinglass"
install -Dm644 packaging/lookinglass.svg "$ICONS/lookinglass.svg"
mkdir -p "$APPS"
sed -e "s|@BIN@|$BIN_DIR/lookinglass|g" -e "s|@ARGS@|$ARGS|g" -e "s| *$||" \
    packaging/lookinglass.desktop.in > "$APPS/lookinglass.desktop"
command -v desktop-file-validate >/dev/null && desktop-file-validate "$APPS/lookinglass.desktop"
refresh

echo "Installed LookinGlass -> $BIN_DIR/lookinglass"
echo "Menu entry runs: lookinglass ${ARGS:-(no flags: uses Settings > On launch)}"
