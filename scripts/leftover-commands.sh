#!/bin/sh
# Commands left running, for scripts/steps/hub-commands.txt.
#   leftover NAME [wait]   a sleep in the background (its pid in $HOME/NAME.background), and with
#                          `wait`, one the command itself waits for ($HOME/NAME.running)
#   leftover alive FILE    fails unless the process whose pid $HOME/FILE has is running
#   leftover gone FILE     fails unless it ends within 5 s
running() {
    stat=$(cat "/proc/$(cat "$HOME/$1")/stat" 2>/dev/null) || return 1
    case $stat in *") Z "*) return 1 ;; esac
}
case $1 in
alive) running "$2" ;;
gone)
    for _ in $(seq 50); do
        running "$2" || exit 0
        sleep 0.1
    done
    exit 1
    ;;
*)
    sleep 600 >/dev/null 2>&1 &
    echo $! >"$HOME/$1.background"
    if [ "${2:-}" = wait ]; then
        echo $$ >"$HOME/$1.running"
        exec sleep 600
    fi
    ;;
esac
