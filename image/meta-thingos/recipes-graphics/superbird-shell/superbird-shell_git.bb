SUMMARY = "ThingOS native 60fps Slint homescreen shell"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"

inherit cargo externalsrc systemd

EXTERNALSRC = "${SUPERBIRD_MONOREPO_DIR}/crates/shell"
EXTERNALSRC_BUILD = "${WORKDIR}/build"

CARGO_MANIFEST_PATH = "${SUPERBIRD_MONOREPO_DIR}/Cargo.toml"
CARGO_BUILD_FLAGS:append = " -p superbird-shell --bin superbird-shell"

DEPENDS += "wayland libxkbcommon fontconfig freetype mesa"
RDEPENDS:${PN} += "wayland mesa fontconfig superbirdd"

SYSTEMD_SERVICE:${PN} = "superbird-shell.service"
SYSTEMD_AUTO_ENABLE:${PN} = "enable"

do_install() {
    install -d ${D}${bindir}
    install -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/superbird-shell ${D}${bindir}/superbird-shell
}

FILES:${PN} += "${bindir}/superbird-shell"
