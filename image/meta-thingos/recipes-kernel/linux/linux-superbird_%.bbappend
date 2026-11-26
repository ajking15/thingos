# ThingOS kernel additions on top of meta-superbird's linux-superbird.
# linux-superbird's do_configure merges every *.cfg fragment in UNPACKDIR, so adding
# one to SRC_URI is all that's needed.
FILESEXTRAPATHS:prepend := "${THISDIR}/files:"

SRC_URI += "file://thingos-bnep.cfg"
