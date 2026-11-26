# ThingOS boot logo in place of meta-superbird's stock one. u-boot paints logo.bmp from
# boot_a/b over its built-in logo while the display comes up.
# files/thingos-bootup.bmp: 480x800 RGB565 (BI_BITFIELDS, bottom-up), rotated 90 degrees
# clockwise because the panel is portrait and shown landscape.
FILESEXTRAPATHS:prepend := "${THISDIR}/files:"
