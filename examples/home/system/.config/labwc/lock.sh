#!/bin/bash

start() {
    swayidle -d -w \
    timeout 300 'swaylock -f -c 000000' \
    timeout 600 'wlopm --off \*' \
    resume 'wlopm --on \*' \
    before-sleep 'swaylock -f -c 000000' >/tmp/si.log 2>&1 &
    echo $! > /run/user/$(id -u)/swayidle.pid
}

menu() {
    labnag \
        -f "Hack Regular 10" \
        -m "Choose your logout option" \
        -Z "  Lock   " "lock-wayland lock" \
        -Z " Logout  " "labwc -e" \
        -Z "Shutdown " "systemctl poweroff" \
        -Z " Reboot  " "systemctl reboot" \
        -Z "Hibernate" "systemctl hibernate" \
        -Z " Suspend " "systemctl suspend" \
        -Z " Cancel  " \
        --background-color 00ffff \
        --button-background-color 00ffff \
        --button-border-color 00ccccaa \
        --text-color 000000 \
        --button-text-color 000000 \
        --button-gap 8 \
        --button-margin-right 0 \
        --button-padding 5 \
        --button-border-size 2 \
        -t 60
}

on() {
    # Foreground manual lock: do not turn off outputs before LOCKED readiness,
    # or after this command returns (which is after unlock).
    exec lock-wayland lock
}

[ "$#" -gt 0 ] || set -- on
"$@"
