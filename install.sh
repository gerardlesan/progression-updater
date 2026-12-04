#!/usr/bin/env sh
set -eu

# Progression Updater Linux installer (re-runnable to update).
# Works both standalone (`curl -fsSL ... | sh`) and from a local tarball or source checkout.

REPO="gerardlesan/progression-updater"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_ROOT="${HOME}/.local/share/icons/hicolor"

SCRIPT_DIR=""
if [ -n "${0:-}" ] && [ -f "$0" ]; then
    SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
fi

install_from_dir() {
    src_dir="$1"
    binary_src=""

    if [ -x "${src_dir}/progressionupdt" ]; then
        binary_src="${src_dir}/progressionupdt"
    elif [ -x "${src_dir}/target/release/progressionupdt" ]; then
        binary_src="${src_dir}/target/release/progressionupdt"
    elif [ -f "${src_dir}/Cargo.toml" ]; then
        if ! command -v cargo >/dev/null 2>&1; then
            echo "Error: cargo is required to build from source." >&2
            exit 1
        fi
        echo "Building Progression Updater (release)..."
        cargo build --release --manifest-path "${src_dir}/Cargo.toml"
        binary_src="${src_dir}/target/release/progressionupdt"
    else
        return 1
    fi

    mkdir -p "${BIN_DIR}" "${APP_DIR}"
    install -m 755 "${binary_src}" "${BIN_DIR}/progressionupdt"

    # The Progression Modpack emblem, one PNG per size (built by assets/make_icon.py).
    for png in "${src_dir}"/assets/icons/progressionupdticon-*.png; do
        [ -f "${png}" ] || continue
        size="${png##*-}"
        size="${size%.png}"
        install -D -m 644 "${png}" "${ICON_ROOT}/${size}x${size}/apps/progressionupdt.png"
    done
    # Earlier versions installed a placeholder SVG that would shadow the PNGs.
    rm -f "${ICON_ROOT}/scalable/apps/progressionupdt.svg"
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t "${ICON_ROOT}" >/dev/null 2>&1 || true
    fi

    if [ -f "${src_dir}/assets/progressionupdt.desktop" ]; then
        sed "s|^Exec=.*|Exec=${BIN_DIR}/progressionupdt|" \
            "${src_dir}/assets/progressionupdt.desktop" > "${APP_DIR}/progressionupdt.desktop"
        chmod 644 "${APP_DIR}/progressionupdt.desktop"
    fi

    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true
    fi

    echo "Installed Progression Updater to ${BIN_DIR}/progressionupdt"
    echo "Launcher entry added to ${APP_DIR}/progressionupdt.desktop"
    case ":${PATH}:" in
        *":${BIN_DIR}:"*) ;;
        *) echo "Note: add ${BIN_DIR} to your PATH to run 'progressionupdt' from a terminal." ;;
    esac
}

if [ -n "${SCRIPT_DIR}" ] && install_from_dir "${SCRIPT_DIR}"; then
    exit 0
fi

# Remote mode: download the latest Linux release tarball and install it.
OS="$(uname -s)"
ARCH="$(uname -m)"
if [ "${OS}" != "Linux" ]; then
    echo "Error: this installer is for Linux (detected ${OS})." >&2
    exit 1
fi
case "${ARCH}" in
    x86_64|amd64) ;;
    *)
        echo "Error: prebuilt Linux binaries are x86_64 only (detected ${ARCH})." >&2
        exit 1
        ;;
esac

if ! command -v curl >/dev/null 2>&1; then
    echo "Error: curl is required to download Progression Updater." >&2
    exit 1
fi
if ! command -v tar >/dev/null 2>&1; then
    echo "Error: tar is required to extract Progression Updater." >&2
    exit 1
fi

echo "Fetching latest Progression Updater release..."
LATEST_URL="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
TAG="${LATEST_URL##*/}"
VERSION="${TAG#v}"
if [ -z "${TAG}" ] || [ "${TAG}" = "latest" ]; then
    echo "Error: could not determine latest release tag from GitHub." >&2
    exit 1
fi

ARCHIVE="progressionupdt-${VERSION}-linux-x86_64.tar.gz"
DOWNLOAD_URL="https://github.com/${REPO}/releases/download/${TAG}/${ARCHIVE}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT INT TERM

echo "Downloading Progression Updater ${VERSION}..."
curl -fL --progress-bar -o "${TMP_DIR}/${ARCHIVE}" "${DOWNLOAD_URL}"

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}"
EXTRACT_DIR="${TMP_DIR}/progressionupdt-${VERSION}-linux-x86_64"
if [ ! -d "${EXTRACT_DIR}" ]; then
    EXTRACT_DIR="$(find "${TMP_DIR}" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
fi

if ! install_from_dir "${EXTRACT_DIR}"; then
    echo "Error: downloaded archive did not contain the expected progressionupdt binary." >&2
    exit 1
fi
