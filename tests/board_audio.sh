#!/bin/bash
# Run from a native, ordinary Linux account. Never stop an existing service here.
set -euo pipefail
if [[ $# != 1 && ( $# != 3 || ( $2 != --usb && $2 != --card ) ) ]]; then
    echo 'usage: bash tests/board_audio.sh ./hotcat [--usb CARD_ID | --card CARD_ID]' >&2
    exit 2
fi
bin=$(realpath -e -- "$1")
shift
[[ -x "$bin" && -f "$bin" && $EUID != 0 ]]
tests=$(cd -- "$(dirname -- "$0")" && pwd -P)
args=()
if (( $# )); then
    [[ $2 =~ ^[a-zA-Z0-9_]+$ ]]
    cards=()
    for id in /proc/asound/card[0-9]*/id; do
        if [[ -f $id && $(<"$id") == "$2" ]]; then
            cards+=("$(basename "$(dirname "$id")")")
        fi
    done
    if (( ${#cards[@]} != 1 )); then
        echo 'Expected exactly one matching ALSA card.' >&2
        exit 2
    fi
    index=${cards[0]#card}
    command -v fuser >/dev/null
    for node in /dev/snd/pcmC${index}D0{p,c}; do
        [[ -c $node && -r $node && -w $node ]]
        if fuser -s "$node"; then
            echo "Busy PCM endpoint: $node" >&2
            exit 1
        elif (( $? != 1 )); then
            echo "Unable to check PCM endpoint: $node" >&2
            exit 1
        fi
    done
    args=(--dev-bind /dev/snd /dev/snd)
fi
exec bwrap --die-with-parent --unshare-net --unshare-pid --new-session \
    --ro-bind /usr /usr --ro-bind /lib /lib --ro-bind /bin /bin --ro-bind /etc /etc \
    --ro-bind /sys /sys --dev /dev "${args[@]}" --proc /proc --tmpfs /tmp \
    --ro-bind "$tests" /work/tests --ro-bind "$bin" /work/hotcat \
    --chdir /work --clearenv --setenv PATH /usr/bin:/bin --setenv LANG C.UTF-8 \
    --setenv HOME /tmp --setenv TMPDIR /tmp \
    /usr/bin/python3 -u -B tests/board_audio.py /work/hotcat "$@"
