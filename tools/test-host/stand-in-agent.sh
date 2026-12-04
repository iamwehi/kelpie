#!/bin/bash
# A stand-in coding agent for the test host only: it is installed as `claude` in the container so
# that sessions started from the app have something herdr recognises, without a real agent or
# account. It draws screens matching herdr's Claude detection rules: an idle prompt, a working
# spinner for a few seconds per message, and a yes/no permission question for messages that
# contain "ask". Not a real agent; it never runs anything.

rule() { printf '─%.0s' {1..60}; printf '\n'; }

idle() {
    rule
    printf '> \n'
    rule
    printf '  ? for shortcuts\n'
}

work() {
    for i in 1 2 3 4; do
        printf '\r✻ Working on it… (%ds · esc to interrupt)' "$i"
        sleep 1
    done
    printf '\r\033[K'
}

printf '✻ Welcome to the Kelpie stand-in agent (%s)\n\n' "$PWD"
idle
while IFS= read -r line; do
    [ -z "$line" ] && { idle; continue; }
    printf '\n'
    work
    if [[ $line == *ask* ]]; then
        printf '● I want to run: touch kelpie-was-here\n\n'
        printf ' Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n'
        printf ' Esc to cancel · Enter to confirm\n'
        IFS= read -r answer
        # Real agents redraw in place; clear so the answered question is gone from the screen.
        printf '\033[2J\033[H'
        work
        case $answer in
            1 | y | Y | '') printf '● Done (pretend): nothing was actually run.\n\n' ;;
            *) printf '● Okay, I will not run it.\n\n' ;;
        esac
    else
        printf '● You said: %s\n  (This is a stand-in agent; it only echoes.)\n\n' "$line"
    fi
    idle
done
