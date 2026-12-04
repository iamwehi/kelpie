#!/bin/sh
# A pretend coding agent for trying Kelpie without a real one. Run it in a herdr pane: it works
# for a few seconds, then asks for permission (herdr shows it as blocked) until you answer.
set -eu

[ "${HERDR_ENV:-}" = 1 ] && [ -n "${HERDR_PANE_ID:-}" ] || {
    echo "run this inside a herdr pane" >&2
    exit 1
}
herdr_bin=${HERDR_BIN_PATH:-herdr}
source_id=custom:kelpie-demo
seq=$(date +%s)000

report() {
    seq=$((seq + 1))
    "$herdr_bin" pane report-agent "$HERDR_PANE_ID" --source "$source_id" --agent demo \
        --state "$1" --seq "$seq" >/dev/null
}

release() {
    "$herdr_bin" pane release-agent "$HERDR_PANE_ID" --source "$source_id" --agent demo \
        --seq $((seq + 1)) >/dev/null 2>&1 || true
}
trap release EXIT
trap 'exit 130' INT TERM

task=1
while :; do
    report working
    echo "Working on task $task..."
    sleep "${DEMO_WORK_SECONDS:-5}"
    report blocked
    printf 'Apply the changes for task %s? [y/n] ' "$task"
    read -r answer || exit 0
    case $answer in
        y* | Y*) echo "Applied." ;;
        *) echo "Skipped." ;;
    esac
    task=$((task + 1))
done
