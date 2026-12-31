#!/bin/sh
# Daily check that the undocumented YouTube Music interface still works.
#
# Updates a checkout of the public repository, runs the ignored live tests
# (cargo test -p spotiplayer-core youtube -- --ignored), retries once after a
# pause, and reports to ntfy. A message is sent when the state changes: when
# it breaks, when the cause of the break changes, and once when it works again.
#
# Environment:
#   NTFY_URL       full topic URL, e.g. https://ntfy.example.org/topic (required)
#   NTFY_TOKEN     access token for the topic (optional)
#   REPO_DIR       checkout location (default: ~/.local/share/spotiplayer-youtube-check/repo)
#   REPO_URL       repository to check (default: the public GitLab repository)
#   STATE_FILE     last result (default: ~/.local/state/spotiplayer-youtube-check/state)
#   RETRY_DELAY    seconds before the second attempt (default: 900)
#   CARGO_TARGET_DIR  build directory (default: inside the checkout, .cache/target)
#
# Usage: check-youtube.sh [--test-notify]
# Exit status: 0 when the check passes, 1 when it fails.

set -u

REPO_URL=${REPO_URL:-https://gitlab.com/lsdevteam/spotiplayer.git}
REPO_DIR=${REPO_DIR:-$HOME/.local/share/spotiplayer-youtube-check/repo}
STATE_FILE=${STATE_FILE:-$HOME/.local/state/spotiplayer-youtube-check/state}
RETRY_DELAY=${RETRY_DELAY:-900}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$REPO_DIR/.cache/target}

WORK=$(mktemp -d) || exit 1
trap 'rm -rf "$WORK"' EXIT INT TERM

log() {
    printf '%s %s\n' "$(date -Is)" "$*"
}

# notify TITLE PRIORITY MESSAGE: returns non-zero when the message was not sent.
notify() {
    if [ -z "${NTFY_URL:-}" ]; then
        log "NTFY_URL is not set; cannot send: $1"
        return 1
    fi
    if [ -n "${NTFY_TOKEN:-}" ]; then
        curl -fsS --max-time 30 -H "Title: $1" -H "Priority: $2" \
            -H "Authorization: Bearer $NTFY_TOKEN" -d "$3" "$NTFY_URL" >/dev/null
    else
        curl -fsS --max-time 30 -H "Title: $1" -H "Priority: $2" \
            -d "$3" "$NTFY_URL" >/dev/null
    fi
}

# check_once: prints one word: ok, fetch_failed, build_failed, tests_failed or no_tests.
# Details are written to $WORK/output.
check_once() {
    if [ -d "$REPO_DIR/.git" ]; then
        git -C "$REPO_DIR" fetch --quiet --depth 1 origin main >"$WORK/output" 2>&1 &&
            git -C "$REPO_DIR" reset --hard --quiet FETCH_HEAD >>"$WORK/output" 2>&1 ||
            { echo fetch_failed; return; }
    else
        rm -rf "$REPO_DIR"
        mkdir -p "$(dirname "$REPO_DIR")"
        git clone --quiet --depth 1 --branch main "$REPO_URL" "$REPO_DIR" >"$WORK/output" 2>&1 ||
            { echo fetch_failed; return; }
    fi

    cd "$REPO_DIR" || { echo fetch_failed; return; }

    if ! cargo test --no-run -p spotiplayer-core >"$WORK/output" 2>&1; then
        echo build_failed
        return
    fi

    cargo test -p spotiplayer-core youtube -- --ignored >"$WORK/output" 2>&1
    status=$?

    # Number of tests run, summed over all test binaries ("running N tests").
    ran=$(sed -n 's/^running \([0-9][0-9]*\) test.*/\1/p' "$WORK/output" |
        awk '{ sum += $1 } END { print sum + 0 }')

    if [ "$status" -eq 0 ] && [ "$ran" -gt 0 ]; then
        echo ok
    elif [ "$status" -eq 0 ]; then
        echo no_tests
    elif grep -q -e 'test result: FAILED' -e 'panicked at' "$WORK/output"; then
        echo tests_failed
    else
        echo build_failed
    fi
}

describe() {
    case "$1" in
        ok) echo "YouTube Music works again. The live tests pass." ;;
        fetch_failed) echo "The check could not fetch the repository." ;;
        build_failed) echo "The check could not build or run the tests." ;;
        tests_failed) echo "The live YouTube Music tests fail. YouTube may have changed." ;;
        no_tests) echo "The test filter matched no tests, so nothing was checked." ;;
    esac
}

if [ "${1:-}" = "--test-notify" ]; then
    notify "YouTube check: test" default "Test notification from the YouTube Music check." &&
        log "test notification sent" && exit 0
    log "test notification failed"
    exit 1
fi

result=$(check_once)
if [ "$result" != ok ]; then
    log "first attempt: $result; trying again in ${RETRY_DELAY}s"
    sleep "$RETRY_DELAY"
    result=$(check_once)
fi
log "result: $result"

prev=none
[ -f "$STATE_FILE" ] && prev=$(cat "$STATE_FILE")

# Tell the user only when the state changes.
send=no
if [ "$result" = ok ]; then
    [ "$prev" != ok ] && [ "$prev" != none ] && send=recovered
else
    [ "$result" != "$prev" ] && send=failed
fi

rc=0
if [ "$send" = recovered ]; then
    notify "YouTube check: works again" default "$(describe ok)" || rc=1
elif [ "$send" = failed ]; then
    detail=$(grep -m 3 -e 'panicked at' -e 'FAILED' -e '^error' "$WORK/output" 2>/dev/null)
    notify "YouTube check: failed" high "$(describe "$result")
$detail" || rc=1
fi

# Keep the old state when the message could not be sent, so it is sent again.
if [ "$rc" -eq 0 ]; then
    mkdir -p "$(dirname "$STATE_FILE")"
    printf '%s\n' "$result" >"$STATE_FILE"
fi

[ "$result" = ok ] && exit "$rc"
exit 1
