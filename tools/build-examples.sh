#!/usr/bin/env bash
#
# Compile-prove every example app for the real firmware target
# (armv7a-none-eabihf). This is the coverage the `deluge` facade + the
# `#[deluge::app]` macro get — they can't be unit-tested on a host target
# (embassy-executor ARM bring-up), so building every example exercises the
# whole capability surface end to end.
#
# Usage: tools/build-examples.sh   (needs the nightly toolchain + rust-src)
set -euo pipefail

cd "$(dirname "$0")/.."

# Examples that use the GPL deluge-ui-toolkit need a global allocator, so they
# build with `-Zbuild-std=core,alloc` (the `build-fw-alloc` alias).
ALLOC_EXAMPLES=(oled_menu oled_hmenu)

is_alloc() {
    local name="$1"
    for a in "${ALLOC_EXAMPLES[@]}"; do
        [ "$a" = "$name" ] && return 0
    done
    return 1
}

for dir in examples/baremetal/*/; do
    name="$(basename "$dir")"
    if is_alloc "$name"; then
        echo "==> build-fw-alloc -p $name"
        cargo build-fw-alloc -p "$name"
    else
        echo "==> build-fw -p $name"
        cargo build-fw -p "$name"
    fi
done

# The event stream in an image: an app with `events` (the scaffold's `build.rs`) links the records' sections, the
# build-id note and the RTT block, and points the HAL's fault reports at RTT up 1; at the trace floor its stats too.
tools="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
check_events_image() {
    local elf="$1"; shift
    local sections symbols
    sections="$("$tools/llvm-readobj" --elf-output-style=GNU --sections --wide "$elf")"
    for s in .deluge.sites .deluge.channels .deluge.channel_names .note.gnu.build-id "$@"; do
        grep -q " $s " <<<"$sections" || { echo "$elf: no $s section" >&2; exit 1; }
    done
    # Channel names are never loaded: no segment holds them.
    if "$tools/llvm-readobj" --elf-output-style=GNU --segments --wide "$elf" \
        | grep -qE "^ +[0-9]+ .*\.deluge\.channel_names"; then
        echo "$elf: .deluge.channel_names is loaded" >&2; exit 1
    fi
    symbols="$("$tools/llvm-nm" "$elf")"
    grep -q " B _SEGGER_RTT$" <<<"$symbols" || { echo "$elf: no _SEGGER_RTT" >&2; exit 1; }
    grep -q "^00000001 A _rza1_rt_fault_up$" <<<"$symbols" || { echo "$elf: fault reports not on up 1" >&2; exit 1; }
}
echo "==> build-fw -p blinky --features events"
cargo build-fw -p blinky --features events
check_events_image target/armv7a-none-eabihf/debug/blinky
check_events_image target/armv7a-none-eabihf/debug/usb_log
echo "==> build-fw -p events_demo --features floor-trace"
cargo build-fw -p events_demo --features floor-trace
check_events_image target/armv7a-none-eabihf/debug/events_demo .deluge.stats

echo "==> All examples built."
