#!/usr/bin/env bash
# Builds the release deliverable: one self-extracting installer,
# dist/progressionupdt-<version>-linux-x86_64.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VERSION="$(grep -oP 'APP_VERSION: &str = "\K[^"]+' "${ROOT}/src/app_meta.rs")"
OUT_DIR="${ROOT}/dist"
OUT="${OUT_DIR}/progressionupdt-${VERSION}-linux-x86_64.sh"

cargo build --release --manifest-path "${ROOT}/Cargo.toml"

STAGE="$(mktemp -d)"
trap 'rm -rf "${STAGE}"' EXIT
mkdir -p "${STAGE}/assets/icons"
install -m 755 "${ROOT}/target/release/progressionupdt" "${STAGE}/progressionupdt"
strip "${STAGE}/progressionupdt" 2>/dev/null || true
install -m 755 "${ROOT}/install.sh" "${STAGE}/install.sh"
install -m 644 "${ROOT}/assets/progressionupdt.desktop" "${STAGE}/assets/"
install -m 644 "${ROOT}"/assets/icons/progressionupdticon-*.png "${STAGE}/assets/icons/"

mkdir -p "${OUT_DIR}"
sed "s/@VERSION@/${VERSION}/g" > "${OUT}" <<'STUB'
#!/usr/bin/env bash
# Progression Updater @VERSION@ installer for Linux (x86_64).
# Run it again to update. Installs into ~/.local, no root needed for the app itself.
set -euo pipefail
echo "Progression Updater @VERSION@"

TMP="$(mktemp -d)"
trap 'rm -rf "${TMP}"' EXIT
START="$(awk '/^__ARCHIVE_BELOW__$/ { print NR + 1; exit }' "$0")"
tail -n +"${START}" "$0" | tar -xz -C "${TMP}"

# Prerequisites: the libraries the app links, plus the Vulkan loader it opens at runtime.
missing="$(ldd "${TMP}/progressionupdt" 2>/dev/null | awk '/not found/ { print $1 }' | tr '\n' ' ')"
# (no `grep -q` here: with pipefail its early exit would fail the pipeline)
if ! ldconfig -p 2>/dev/null | grep 'libvulkan.so.1' >/dev/null; then
    missing="${missing}libvulkan.so.1"
fi
if [[ -n "${missing// /}" ]]; then
    echo "Missing system libraries: ${missing}"
    if command -v pacman >/dev/null; then
        cmd=(sudo pacman -S --needed vulkan-icd-loader libxkbcommon libxkbcommon-x11 wayland libxcb)
    elif command -v apt-get >/dev/null; then
        cmd=(sudo apt-get install -y libvulkan1 libxkbcommon0 libxkbcommon-x11-0 libwayland-client0 libxcb1)
    elif command -v dnf >/dev/null; then
        cmd=(sudo dnf install -y vulkan-loader libxkbcommon libxkbcommon-x11 libwayland-client libxcb)
    else
        echo "Install them with your package manager, then run this installer again."
        exit 1
    fi
    if [[ -t 0 ]]; then
        read -r -p "Install them now with: ${cmd[*]} ? [Y/n] " answer
        [[ "${answer:-y}" =~ ^[Yy]$ ]] || exit 1
        "${cmd[@]}"
    else
        echo "Install them with: ${cmd[*]}"
        exit 1
    fi
fi

if ! command -v steam >/dev/null; then
    echo "Note: Steam was not found. Apply and rollback need the Steam client running."
fi

bash "${TMP}/install.sh"
echo "Done. Open Progression Updater from your launcher, or run: progressionupdt"
exit 0
__ARCHIVE_BELOW__
STUB
tar -czf - -C "${STAGE}" . >> "${OUT}"
chmod 755 "${OUT}"
echo "Built ${OUT} ($(du -h "${OUT}" | cut -f1))"
