SUMMARY = "ThingOS OOM-protected system daemon (superbirdd)"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"

inherit cargo externalsrc systemd

EXTERNALSRC = "${SUPERBIRD_MONOREPO_DIR}/crates/daemon"
EXTERNALSRC_BUILD = "${WORKDIR}/build"

CARGO_MANIFEST_PATH = "${SUPERBIRD_MONOREPO_DIR}/Cargo.toml"
CARGO_BUILD_FLAGS:append = " -p superbird-daemon --bin superbirdd --features swupdate-ffi"

DEPENDS += "swupdate libubootenv"
RDEPENDS:${PN} += "libubootenv-bin bluez5 systemd"

SYSTEMD_SERVICE:${PN} = "superbirdd.service"
SYSTEMD_AUTO_ENABLE:${PN} = "enable"

do_install() {
    install -d ${D}${bindir}
    install -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/superbirdd ${D}${bindir}/superbirdd
}

FILES:${PN} += "${bindir}/superbirdd"
