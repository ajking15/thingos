SUMMARY = "ThingOS Wayland compositor config, WebView launcher, and systemd units"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"

SRC_URI = " \
    file://weston.ini \
    file://superbird-webview \
    file://superbird-surface-ctl \
    file://superbirdd.service \
    file://superbird-compositor.service \
    file://superbird-shell.service \
    file://62-thingos-input.rules \
    file://80-thingos-bnep.network \
"

inherit systemd

SYSTEMD_SERVICE:${PN} = " \
    superbirdd.service \
    superbird-compositor.service \
    superbird-shell.service \
"
SYSTEMD_AUTO_ENABLE:${PN} = "enable"

RDEPENDS:${PN} = " \
    weston \
    chromium-ozone-wayland \
    systemd \
    systemd-thingos-config \
"

do_install() {
    install -d ${D}${bindir}
    install -m 0755 ${UNPACKDIR}/superbird-webview ${D}${bindir}/superbird-webview
    install -m 0755 ${UNPACKDIR}/superbird-surface-ctl ${D}${bindir}/superbird-surface-ctl

    install -d ${D}${sysconfdir}/thingos
    install -m 0644 ${UNPACKDIR}/weston.ini ${D}${sysconfdir}/thingos/weston.ini

    install -d ${D}${systemd_system_unitdir}
    install -m 0644 ${UNPACKDIR}/superbirdd.service ${D}${systemd_system_unitdir}/superbirdd.service
    install -m 0644 ${UNPACKDIR}/superbird-compositor.service ${D}${systemd_system_unitdir}/superbird-compositor.service
    install -m 0644 ${UNPACKDIR}/superbird-shell.service ${D}${systemd_system_unitdir}/superbird-shell.service

    install -d ${D}${sysconfdir}/udev/rules.d
    install -m 0644 ${UNPACKDIR}/62-thingos-input.rules ${D}${sysconfdir}/udev/rules.d/62-thingos-input.rules

    install -d ${D}${systemd_unitdir}/network
    install -m 0644 ${UNPACKDIR}/80-thingos-bnep.network ${D}${systemd_unitdir}/network/80-thingos-bnep.network
}

FILES:${PN} += " \
    ${bindir}/superbird-webview \
    ${bindir}/superbird-surface-ctl \
    ${sysconfdir}/thingos/weston.ini \
    ${sysconfdir}/udev/rules.d/62-thingos-input.rules \
    ${systemd_unitdir}/network/80-thingos-bnep.network \
    ${systemd_system_unitdir}/*.service \
"
