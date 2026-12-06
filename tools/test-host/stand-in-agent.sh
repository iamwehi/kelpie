#!/bin/bash
# A stand-in coding agent for the test host only: it is installed as `claude` in the container so
# that sessions started from the app have something herdr recognises, without a real agent or
# account. It draws screens matching herdr's Claude detection rules: an idle prompt, a working
# spinner for a few seconds per message, and a yes/no permission question for messages that
# contain "ask". Messages that contain "question" get Claude Code's question picker
# (AskUserQuestion): two questions, one with a single choice and one with several, answered with
# the same keys as the real one (digits, Down, Enter, a review screen). It keeps a transcript in
# Claude Code's format, so the app shows the conversation as messages and the questions as a
# form. Not a real agent; it never runs anything.

rule() { printf '─%.0s' {1..60}; printf '\n'; }

# The transcript, where Claude Code keeps it, and the record naming this process's session.
CLAUDE_DIR=${CLAUDE_CONFIG_DIR:-$HOME/.claude}
SESSION=$(cat /proc/sys/kernel/random/uuid)
PROJECT=$CLAUDE_DIR/projects/$(printf '%s' "$PWD" | sed 's/[^A-Za-z0-9]/-/g')
TRANSCRIPT=$PROJECT/$SESSION.jsonl
mkdir -p "$PROJECT" "$CLAUDE_DIR/sessions"

json() {
    local s=$1
    s=${s//\\/\\\\}
    s=${s//\"/\\\"}
    s=${s//$'\n'/\\n}
    s=${s//$'\r'/\\r}
    s=${s//$'\t'/\\t}
    printf '"%s"' "$s"
}
printf '{"pid":%d,"sessionId":"%s","cwd":%s}\n' $$ "$SESSION" "$(json "$PWD")" >"$CLAUDE_DIR/sessions/$$.json"
trap 'rm -f "$CLAUDE_DIR/sessions/$$.json"' EXIT

record_user() {
    printf '{"type":"user","message":{"role":"user","content":%s}}\n' "$(json "$1")" >>"$TRANSCRIPT"
}
record_reply() {
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":%s}]}}\n' \
        "$(json "$1")" >>"$TRANSCRIPT"
}
record_result() {
    printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"%s","content":%s,"is_error":%s}]}}\n' \
        "$1" "$(json "$2")" "${3:-false}" >>"$TRANSCRIPT"
}

Q1='Which database should the cache use?'
Q1_OPTIONS=(SQLite Postgres Redis)
Q1_NOTES=('One file, no server to run' 'Shared with the API, already backed up' 'In memory: fastest, gone on restart')
Q2='Which checks should run on every push?'
Q2_OPTIONS=(fmt clippy tests)

# One key: a character, or enter, down, up, esc (the terminal is in non-canonical mode).
key() {
    local c rest
    IFS= read -rsn1 c
    case $c in
        '') KEY=enter ;;
        $'\e')
            IFS= read -rsn2 -t 0.05 rest
            case $rest in
                '[B' | OB) KEY=down ;;
                '[A' | OA) KEY=up ;;
                *) KEY=esc ;;
            esac
            ;;
        *) KEY=$c ;;
    esac
}

# Text typed (or pasted) up to Enter.
line_of_text() {
    local c text=
    while IFS= read -rsn1 c && [ -n "$c" ]; do
        text+=$c
        printf '%s' "$c"
    done
    text=${text//$'\e[200~'/}
    TEXT=${text//$'\e[201~'/}
}

tabs() {
    printf '\033[2J\033[H ←  %s Database  %s CI  ✔ Submit  →\n\n' "$1" "$2"
}

footer() {
    rule
    printf '  %d. Chat about this\n\n' "$1"
    printf ' Enter to select · Tab/Arrow keys to navigate · Esc to cancel\n'
}

# Asks Q1 and Q2 as Claude Code's picker does; the answers end in the transcript as the tool's
# result. Returns 1 when the user chose to chat instead, or cancelled.
ask_questions() {
    local id="toolu_standin_$RANDOM" answer1= i
    local -A chosen=()
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"%s","name":"AskUserQuestion","input":{"questions":[{"question":%s,"header":"Database","multiSelect":false,"options":[{"label":"SQLite","description":%s},{"label":"Postgres","description":%s},{"label":"Redis","description":%s}]},{"question":%s,"header":"CI","multiSelect":true,"options":[{"label":"fmt","description":"Formatting"},{"label":"clippy","description":"Lints"},{"label":"tests","description":"The test suite"}]}]}}]}}\n' \
        "$id" "$(json "$Q1")" "$(json "${Q1_NOTES[0]}")" "$(json "${Q1_NOTES[1]}")" "$(json "${Q1_NOTES[2]}")" "$(json "$Q2")" >>"$TRANSCRIPT"
    stty -icanon -echo
    tabs ☐ ☐
    printf '%s\n\n' "$Q1"
    for i in 0 1 2; do printf '  %d. %s\n     %s\n' $((i + 1)) "${Q1_OPTIONS[i]}" "${Q1_NOTES[i]}"; done
    printf '  4. Type something.\n'
    footer 5
    while [ -z "$answer1" ]; do
        key
        case $KEY in
            1 | 2 | 3) answer1=${Q1_OPTIONS[KEY - 1]} ;;
            4)
                printf '\n  > '
                line_of_text
                answer1=$TEXT
                ;;
            5)
                stty icanon echo
                record_result "$id" 'The user wants to clarify these questions.' true
                return 1
                ;;
            esc)
                stty icanon echo
                record_result "$id" "The user doesn't want to proceed with this tool use." true
                return 1
                ;;
        esac
    done
    # Several choices: digits toggle, Down moves (past the text row to Submit), Enter on Submit.
    local focus=1 done=
    while [ -z "$done" ]; do
        tabs ☒ ☐
        printf '%s\n\n' "$Q2"
        for i in 1 2 3; do
            printf '%s %d. [%s] %s\n' "$([ $focus = $i ] && printf '❯' || printf ' ')" $i \
                "$([ -n "${chosen[$i]:-}" ] && printf '✔' || printf ' ')" "${Q2_OPTIONS[i - 1]}"
        done
        printf '%s 4. [ ] Type something\n\n' "$([ $focus = 4 ] && printf '❯' || printf ' ')"
        printf '%s Submit\n' "$([ $focus = 5 ] && printf '❯' || printf ' ')"
        footer 5
        key
        case $KEY in
            1 | 2 | 3) if [ -n "${chosen[$KEY]:-}" ]; then unset "chosen[$KEY]"; else chosen[$KEY]=1; fi ;;
            down) [ $focus -lt 5 ] && focus=$((focus + 1)) ;;
            up) [ $focus -gt 1 ] && focus=$((focus - 1)) ;;
            enter)
                if [ $focus = 5 ]; then
                    done=1
                elif [ $focus -le 3 ]; then
                    if [ -n "${chosen[$focus]:-}" ]; then unset "chosen[$focus]"; else chosen[$focus]=1; fi
                fi
                ;;
            5 | esc)
                stty icanon echo
                record_result "$id" 'The user wants to clarify these questions.' true
                return 1
                ;;
        esac
    done
    local answer2=
    for i in 1 2 3; do
        [ -n "${chosen[$i]:-}" ] && answer2+="${answer2:+, }${Q2_OPTIONS[i - 1]}"
    done
    tabs ☒ ☒
    printf ' Review your answers\n\n  %s\n  → %s\n  %s\n  → %s\n\n ❯ 1. Submit answers\n   2. Cancel\n' \
        "$Q1" "$answer1" "$Q2" "$answer2"
    while true; do
        key
        case $KEY in
            enter | 1) break ;;
            2 | esc)
                stty icanon echo
                record_result "$id" "The user doesn't want to proceed with this tool use." true
                return 1
                ;;
        esac
    done
    stty icanon echo
    printf '\033[2J\033[H'
    record_result "$id" "User has answered your questions: \"$Q1\"=\"$answer1\", \"$Q2\"=\"$answer2\". You can now continue with the user's answers in mind."
    ANSWERS="$answer1; checks: ${answer2:-none}"
}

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
    record_user "$line"
    printf '\n'
    work
    if [[ $line == *question* ]]; then
        if ask_questions; then
            work
            printf '● Got it: %s (pretend).\n\n' "$ANSWERS"
            record_reply "Got it: **$ANSWERS**. (This is a stand-in agent; nothing was set up.)"
        else
            printf '\033[2J\033[H● What would you like to talk over?\n\n'
            record_reply 'What would you like to talk over?'
        fi
    elif [[ $line == *ask* ]]; then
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
        record_reply "You said: $line (This is a stand-in agent; it only echoes.)"
    fi
    idle
done
