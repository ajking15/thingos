# Shared by thingos-prod-image and thingos-dev-image. Mirrors the structure of
# meta-superbird's kiosk example images (core-image + superbird image classes).

LICENSE = "MIT"

inherit core-image
inherit superbird-headroom-check
inherit superbird-image
inherit mainline-flashthing

IMAGE_INSTALL = " \
    packagegroup-core-boot \
    packagegroup-superbird-runtime \
    superbird-runtime \
    systemd-thingos-config \
    weston \
    chromium-ozone-wayland \
    bluez5 \
    swupdate \
    libubootenv-bin \
    \
    fontconfig \
    freetype \
    libxkbcommon \
    wayland \
"
# The last group are the shared libraries the prebuilt superbird-shell links
# against. The binaries are copied in by thingos_install_prebuilt below instead
# of being packaged, so nothing else would pull these libraries in.

BAD_RECOMMENDATIONS += "kernel-modules udev-hwdb wpa-supplicant wireless-regdb wireless-regdb-static weston-init"

WKS_FILE = "superbird-mainline.wks.in"

do_image_wic[depends] += " \
    virtual/kernel:do_deploy \
    superbird-uenv:do_deploy \
    superbird-extlinux:do_deploy \
    superbird-logo:do_deploy \
"

EXTRA_IMAGEDEPENDS += "superbird-uboot"

# superbirdd and superbird-shell are cross-compiled outside bitbake (CI job
# `build-binaries-and-apps`, or `just build-device` locally) and installed here.
# Missing binaries fail the build: an image without its shell boots to a black
# screen, which is much harder to diagnose than a failed build.
THINGOS_PREBUILT_DIR ?= "${SUPERBIRD_MONOREPO_DIR}/target/aarch64-unknown-linux-gnu/release"

ROOTFS_POSTPROCESS_COMMAND += "thingos_install_prebuilt; "
thingos_install_prebuilt() {
    install -d ${IMAGE_ROOTFS}/bandaid/bin
    install -d ${IMAGE_ROOTFS}/data/apps
    install -d ${IMAGE_ROOTFS}/data/ctapps

    for bin in superbirdd superbird-shell; do
        if [ ! -f "${THINGOS_PREBUILT_DIR}/$bin" ]; then
            bbfatal "ThingOS: ${THINGOS_PREBUILT_DIR}/$bin is missing. Cross-compile it first (just build-device, or the build-binaries-and-apps CI job)."
        fi
        install -m 0755 "${THINGOS_PREBUILT_DIR}/$bin" "${IMAGE_ROOTFS}${bindir}/$bin"
    done

    if ls "${SUPERBIRD_MONOREPO_DIR}/dist/"*.ctapp >/dev/null 2>&1; then
        cp -f "${SUPERBIRD_MONOREPO_DIR}/dist/"*.ctapp "${IMAGE_ROOTFS}/data/ctapps/"
    else
        bbwarn "ThingOS: no first-party .ctapp bundles in ${SUPERBIRD_MONOREPO_DIR}/dist (run 'just build-apps'); the image will ship without apps."
    fi
}
