SUMMARY = "ThingOS Production Image (Weston + Chromium + BlueZ + SWUpdate + flashthing zip for Terbium)"

require thingos-image-base.inc

# NOTE: still developer-friendly (open root/SSH). Locking this down is tracked in
# docs/IMPLEMENTATION_PLAN.md, Phase 6.1, together with the pairing/install-token flow.
IMAGE_FEATURES += " \
    ssh-server-openssh \
    allow-empty-password \
    allow-root-login \
    empty-root-password \
    post-install-logging \
    serial-autologin-root \
"

IMAGE_FSTYPES = "wic squashfs"
