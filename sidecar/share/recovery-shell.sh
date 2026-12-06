# Sourced by the interactive PID 1 shell. exec replaces it without this trap.
# TODO: is it needed ? Move next to the shell
trap '/opt/busybox/bin/busybox sync; /opt/busybox/bin/busybox reboot -f; while :; do /opt/busybox/bin/busybox sleep 60; done' EXIT
