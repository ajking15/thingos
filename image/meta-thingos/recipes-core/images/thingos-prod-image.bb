SUMMARY = "ThingOS Production Image (Weston + Chromium + BlueZ + SWUpdate + flashthing zip for Terbium)"

require thingos-image-base.inc

# Production: no SSH server, no empty root password, no root login, no serial autologin.
# (base.yml's global EXTRA_IMAGE_FEATURES, which enables all of those, is cleared in
# image/kas/thingos.yml.) Use thingos-dev-image for shell access. Remote management goes
# through superbirdd's admin token instead (docs: README "Security").
IMAGE_FEATURES += "post-install-logging"

IMAGE_FSTYPES = "wic squashfs"
