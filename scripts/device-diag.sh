#!/bin/sh
# Collects what's needed to debug a slow or unresponsive Car Thing. Runs on the device
# (dev image, over SSH): `just diag`, or `ssh root@thingos.local sh -s < scripts/device-diag.sh`.
section() { printf '\n===== %s =====\n' "$1"; }

section "uptime / load"
uptime
section "memory"
free -m
cat /proc/pressure/memory /proc/pressure/cpu 2>/dev/null
section "zram"
cat /sys/block/zram0/mm_stat 2>/dev/null
section "cpufreq"
for p in /sys/devices/system/cpu/cpufreq/policy*; do
    echo "$p: gov=$(cat $p/scaling_governor) cur=$(cat $p/scaling_cur_freq) max=$(cat $p/scaling_max_freq)"
done
tr ' ' '\n' < /proc/cmdline | grep -i cpufreq
section "top processes"
top -b -n 1 | head -25
section "service state"
for u in superbird-compositor superbird-shell superbirdd seatd; do
    printf '%-22s %s (restarts: %s)\n' "$u" "$(systemctl is-active $u 2>&1)" \
        "$(systemctl show -p NRestarts --value $u 2>/dev/null)"
done
systemctl --failed --no-pager
section "listening sockets"
ss -ltnp 2>/dev/null || netstat -ltnp
section "GPU / DRM"
ls -l /dev/dri
lsmod 2>/dev/null | grep -Ei 'panfrost|meson' || echo "(no modules listed; drivers may be built in)"
grep -E 'panfrost|meson.drm' /sys/kernel/debug/dri/*/name 2>/dev/null
section "compositor log (renderer lines)"
journalctl -b -u superbird-compositor --no-pager | grep -Ei 'renderer|EGL|GL_|llvmpipe|softpipe|panfrost|error|warn' | tail -40
section "superbirdd log"
journalctl -b -u superbirdd --no-pager | tail -60
section "shell log"
journalctl -b -u superbird-shell --no-pager | tail -60
section "kernel warnings"
dmesg | grep -Ei 'panfrost|meson-drm|oom|error|fail' | tail -40
