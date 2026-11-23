SUMMARY = "ThingOS Development Image (squashfs-lz4 + SSH + VNC + debug tools)"
LICENSE = "MIT"

inherit superbird-image

IMAGE_FEATURES += "ssh-server-openssh debug-tweaks"
IMAGE_FSTYPES += "squashfs-lz4"

IMAGE_INSTALL:append = " \
    superbirdd \
    superbird-shell \
    superbird-runtime \
    systemd-thingos-config \
    swupdate \
    libubootenv-bin \
    bluez5 \
    weston \
    cog \
    wpewebkit \
    mesa \
    wayvnc \
    htop \
    curl \
    evtest \
    strace \
"

ROOTFS_POSTPROCESS_COMMAND += "create_dev_mountpoints; "
create_dev_mountpoints() {
    install -d ${IMAGE_ROOTFS}/bandaid/bin
    install -d ${IMAGE_ROOTFS}/data/apps
}
