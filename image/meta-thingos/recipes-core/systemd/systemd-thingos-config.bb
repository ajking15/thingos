SUMMARY = "ThingOS cgroup v2 slices, 256 MB lz4 zram, and A/B boot confirmation"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"

SRC_URI = " \
    file://system-daemon.slice \
    file://thingos-shell.slice \
    file://app-runtime.slice \
    file://zram-generator.conf \
    file://superbird-boot-confirm.service \
"

inherit systemd

SYSTEMD_SERVICE:${PN} = "superbird-boot-confirm.service"
SYSTEMD_AUTO_ENABLE:${PN} = "enable"

RDEPENDS:${PN} = "systemd libubootenv-bin"

do_install() {
    install -d ${D}${systemd_system_unitdir}
    install -m 0644 ${UNPACKDIR}/system-daemon.slice ${D}${systemd_system_unitdir}/system-daemon.slice
    install -m 0644 ${UNPACKDIR}/thingos-shell.slice ${D}${systemd_system_unitdir}/thingos-shell.slice
    install -m 0644 ${UNPACKDIR}/app-runtime.slice ${D}${systemd_system_unitdir}/app-runtime.slice
    install -m 0644 ${UNPACKDIR}/superbird-boot-confirm.service ${D}${systemd_system_unitdir}/superbird-boot-confirm.service

    install -d ${D}${sysconfdir}/systemd
    install -m 0644 ${UNPACKDIR}/zram-generator.conf ${D}${sysconfdir}/systemd/zram-generator.conf
}

FILES:${PN} += " \
    ${systemd_system_unitdir}/*.slice \
    ${systemd_system_unitdir}/superbird-boot-confirm.service \
    ${sysconfdir}/systemd/zram-generator.conf \
"
