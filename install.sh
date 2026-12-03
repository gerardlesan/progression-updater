#!/usr/bin/env bash
set -euo pipefail

# Progression Updater Linux installer (re-runnable to update).
# Installs the binary, SVG icon, and .desktop launcher under ~/.local/.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"

BINARY_SRC=""
if [[ -x "${SCRIPT_DIR}/progressionupdt" ]]; then
    BINARY_SRC="${SCRIPT_DIR}/progressionupdt"
elif [[ -x "${SCRIPT_DIR}/target/release/progressionupdt" ]]; then
    BINARY_SRC="${SCRIPT_DIR}/target/release/progressionupdt"
elif [[ -f "${SCRIPT_DIR}/Cargo.toml" ]]; then
    if ! command -v cargo >/dev/null 2>&1; then
        echo "Error: cargo is required to build from source." >&2
        exit 1
    fi
    echo "Building Progression Updater (release)..."
    cargo build --release --manifest-path "${SCRIPT_DIR}/Cargo.toml"
    BINARY_SRC="${SCRIPT_DIR}/target/release/progressionupdt"
else
    echo "Error: progressionupdt binary not found next to install.sh." >&2
    exit 1
fi

mkdir -p "${BIN_DIR}" "${APP_DIR}" "${ICON_DIR}"

install -m 755 "${BINARY_SRC}" "${BIN_DIR}/progressionupdt"

if [[ -f "${SCRIPT_DIR}/assets/progressionupdticon-dark.svg" ]]; then
    install -m 644 "${SCRIPT_DIR}/assets/progressionupdticon-dark.svg" "${ICON_DIR}/progressionupdt.svg"
fi

if [[ -f "${SCRIPT_DIR}/assets/progressionupdt.desktop" ]]; then
    sed "s|^Exec=.*|Exec=${BIN_DIR}/progressionupdt|" \
        "${SCRIPT_DIR}/assets/progressionupdt.desktop" > "${APP_DIR}/progressionupdt.desktop"
    chmod 644 "${APP_DIR}/progressionupdt.desktop"
fi

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true
fi

echo "Installed Progression Updater to ${BIN_DIR}/progressionupdt"
echo "Launcher entry added to ${APP_DIR}/progressionupdt.desktop"
