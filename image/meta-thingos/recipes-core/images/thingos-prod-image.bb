SUMMARY = "ThingOS Production Image (Weston + Chromium + BlueZ + SWUpdate + flashthing zip for Terbium)"
LICENSE = "MIT"

inherit core-image
inherit superbird-headroom-check
inherit superbird-image
inherit mainline-flashthing

IMAGE_FEATURES += " \
    ssh-server-openssh \
    allow-empty-password \
    allow-root-login \
    empty-root-password \
    post-install-logging \
    serial-autologin-root \
"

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
"

BAD_RECOMMENDATIONS += "kernel-modules udev-hwdb wpa-supplicant wireless-regdb wireless-regdb-static weston-init"

IMAGE_FSTYPES = "wic squashfs"
WKS_FILE = "superbird-mainline.wks.in"

do_image_wic[depends] += " \
    virtual/kernel:do_deploy \
    superbird-uenv:do_deploy \
    superbird-extlinux:do_deploy \
    superbird-logo:do_deploy \
"

EXTRA_IMAGEDEPENDS += "superbird-uboot"

ROOTFS_POSTPROCESS_COMMAND += "create_bandaid_mountpoint; "
create_bandaid_mountpoint() {
    install -d ${IMAGE_ROOTFS}/bandaid/bin
    install -d ${IMAGE_ROOTFS}/data/apps
    install -d ${IMAGE_ROOTFS}/data/ctapps
    if [ -f "${SUPERBIRD_MONOREPO_DIR}/target/aarch64-unknown-linux-gnu/release/superbirdd" ]; then
        install -m 0755 "${SUPERBIRD_MONOREPO_DIR}/target/aarch64-unknown-linux-gnu/release/superbirdd" "${IMAGE_ROOTFS}/usr/bin/superbirdd"
    fi
    if [ -f "${SUPERBIRD_MONOREPO_DIR}/target/aarch64-unknown-linux-gnu/release/superbird-shell" ]; then
        install -m 0755 "${SUPERBIRD_MONOREPO_DIR}/target/aarch64-unknown-linux-gnu/release/superbird-shell" "${IMAGE_ROOTFS}/usr/bin/superbird-shell"
    fi
    if [ -d "${SUPERBIRD_MONOREPO_DIR}/dist" ]; then
        cp -f "${SUPERBIRD_MONOREPO_DIR}/dist/"*.ctapp "${IMAGE_ROOTFS}/data/ctapps/" 2>/dev/null || true
    fi
}
