SUMMARY = "ThingOS Development Image (squashfs-lz4 + SSH + debug tools)"

require thingos-image-base.inc

# `debug-tweaks` no longer exists in oe-core; spell out the features it used to imply.
IMAGE_FEATURES += " \
    ssh-server-openssh \
    allow-empty-password \
    allow-root-login \
    empty-root-password \
    post-install-logging \
    serial-autologin-root \
    tools-debug \
"

IMAGE_FSTYPES = "wic squashfs-lz4"
EXTRA_IMAGECMD:squashfs-lz4 = "-b 1M -no-xattrs -all-root -Xhc"

# Same tools upstream's kiosk dev packagegroup uses. No WPE WebKit/cog: no layer
# in this build provides them; the web runtime is Chromium in both images.
IMAGE_INSTALL:append = " \
    wayland-utils \
    libdrm-tests \
    kmscube \
    bash \
    htop \
    strace \
    curl \
    i2c-tools \
    evtest \
"
