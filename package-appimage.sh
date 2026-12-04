#!/usr/bin/env bash
# Builds a universal Linux x86_64 AppImage in dist/ProgressionUpdater-x86_64.AppImage.
# Uses an Ubuntu 22.04 (glibc 2.35) Docker container so the binary runs across
# Arch, Debian, Ubuntu, Fedora, Gentoo, NixOS, and other x86_64 distributions.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VERSION="$(grep -oP 'APP_VERSION: &str = "\K[^"]+' "${ROOT}/src/app_meta.rs")"
OUT_DIR="${ROOT}/dist"
OUT_NAME="ProgressionUpdater-x86_64.AppImage"
TAR_NAME="progressionupdt-${VERSION}-linux-x86_64.tar.gz"
IMAGE_TAG="progressionupdt-appimage-builder:ubuntu2204"

mkdir -p "${OUT_DIR}"

if ! command -v docker >/dev/null 2>&1; then
    echo "Error: docker is required to build the universal AppImage." >&2
    exit 1
fi

# Build the reusable builder image (Ubuntu 22.04 + Rust stable + appimagetool).
docker build -t "${IMAGE_TAG}" - <<'DOCKERFILE'
FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    curl \
    file \
    git \
    libfontconfig1-dev \
    libvulkan-dev \
    libwayland-dev \
    libxcb1-dev \
    libxcb-xkb-dev \
    libxkbcommon-dev \
    libxkbcommon-x11-dev \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH

RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --default-toolchain stable --profile minimal \
    && rustc --version

RUN curl -fsSL -o /usr/local/bin/appimagetool \
    https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage \
    && chmod +x /usr/local/bin/appimagetool
DOCKERFILE

# Run the release build and AppImage assembly inside the container.
# Mounts a persistent Docker volume for Cargo cache and target dir so rebuilds are fast.
docker run --rm \
    -v "${ROOT}:/src:ro" \
    -v "${OUT_DIR}:/out" \
    -v progressionupdt-cargo-cache:/usr/local/cargo/registry \
    -v progressionupdt-cargo-git:/usr/local/cargo/git \
    -v progressionupdt-target:/work/target \
    "${IMAGE_TAG}" \
    bash -euo pipefail -c '
        mkdir -p /work/src
        cp -a /src/Cargo.toml /src/Cargo.lock /src/build.rs /src/src /src/assets /work/src/
        cd /work/src
        CARGO_TARGET_DIR=/work/target cargo build --release

        BIN=/work/target/release/progressionupdt
        strip "${BIN}" 2>/dev/null || true

        APPDIR=/tmp/ProgressionUpdater.AppDir
        rm -rf "${APPDIR}"
        mkdir -p \
            "${APPDIR}/usr/bin" \
            "${APPDIR}/usr/lib" \
            "${APPDIR}/usr/share/applications"

        install -m 755 "${BIN}" "${APPDIR}/usr/bin/progressionupdt"

        # Bundle non-core XKB/XCB helper libraries so minimal distros work out of the box,
        # while leaving core ABI / GPU / display server libs (libc, libxcb, libvulkan, libwayland)
        # to the host system.
        for lib in libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb-xkb.so.1; do
            src_lib="$(ldconfig -p | awk -v name="${lib}" "\$1 == name && \$2 ~ /x86-64/ { print \$4; exit }")"
            if [[ -n "${src_lib}" && -f "${src_lib}" ]]; then
                cp -L "${src_lib}" "${APPDIR}/usr/lib/${lib}"
            fi
        done

        # Desktop entry (root + usr/share/applications), versionless for AppImageLauncher.
        install -m 644 /work/src/assets/progressionupdt.desktop "${APPDIR}/progressionupdt.desktop"
        install -m 644 /work/src/assets/progressionupdt.desktop "${APPDIR}/usr/share/applications/progressionupdt.desktop"

        # Icons: root icon, .DirIcon, and full hicolor theme sizes for AppImageLauncher.
        install -m 644 /work/src/assets/icons/progressionupdticon-256.png "${APPDIR}/progressionupdt.png"
        ln -sf progressionupdt.png "${APPDIR}/.DirIcon"
        for png in /work/src/assets/icons/progressionupdticon-*.png; do
            size="${png##*-}"
            size="${size%.png}"
            install -D -m 644 "${png}" "${APPDIR}/usr/share/icons/hicolor/${size}x${size}/apps/progressionupdt.png"
        done

        cat > "${APPDIR}/AppRun" <<'\''APPRUN'\''
#!/usr/bin/env bash
set -euo pipefail
HERE="$(dirname "$(readlink -f "$0")")"
export LD_LIBRARY_PATH="${HERE}/usr/lib${LD_LIBRARY_PATH:+:${LD_LIBRARY_PATH}}"
exec "${HERE}/usr/bin/progressionupdt" "$@"
APPRUN
        chmod 755 "${APPDIR}/AppRun"

        export ARCH=x86_64
        export APPIMAGE_EXTRACT_AND_RUN=1
        appimagetool --no-appstream "${APPDIR}" "/out/ProgressionUpdater-x86_64.AppImage"
        chmod 755 "/out/ProgressionUpdater-x86_64.AppImage"

        # Also build a portable tar.gz containing the glibc 2.35 binary, install.sh, and assets.
        TAR_STAGE="/tmp/progressionupdt-'"${VERSION}"'-linux-x86_64"
        rm -rf "${TAR_STAGE}"
        mkdir -p "${TAR_STAGE}/assets/icons"
        install -m 755 "${BIN}" "${TAR_STAGE}/progressionupdt"
        install -m 755 /src/install.sh "${TAR_STAGE}/install.sh"
        install -m 644 /work/src/assets/progressionupdt.desktop "${TAR_STAGE}/assets/"
        install -m 644 /work/src/assets/icons/progressionupdticon-*.png "${TAR_STAGE}/assets/icons/"
        tar -czf "/out/progressionupdt-'"${VERSION}"'-linux-x86_64.tar.gz" -C /tmp "progressionupdt-'"${VERSION}"'-linux-x86_64"
    '

echo "Built ${OUT_DIR}/${OUT_NAME} ($(du -h "${OUT_DIR}/${OUT_NAME}" | cut -f1))"
echo "Built ${OUT_DIR}/${TAR_NAME} ($(du -h "${OUT_DIR}/${TAR_NAME}" | cut -f1))"
