#!/bin/sh
# convi dependency audit — Requirement 6.4: the media stack is pure Rust only.
#
# Fails (exit 1) when `cargo tree` shows any ffmpeg/libav*/GStreamer/LAME-family
# crate, any `-sys` native-binding crate, or any other crate known to bind or
# vendor a native (C/C++) media library — whether it would be linked
# dynamically, statically, vendored, or embedded. The rule set mirrors
# tests/audit.rs, which exercises this script against a clean and a doctored
# tree so neither guard can silently rot into an always-passing shell.
#
# Usage:
#   scripts/audit_deps.sh     audit this crate's real cargo tree
#   scripts/audit_deps.sh -   audit cargo tree output piped on stdin

export LC_ALL=C

ROOT=$(CDPATH= cd "$(dirname "$0")/.." && pwd)

# One crate name per line. Cargo prints every package as "name v<version>", so
# extracting that pair filters out tree glyphs, filesystem paths, and
# "(*)"/"(proc-macro)"/"[build-dependencies]" decorations.
extract_names() {
    grep -Eo '[A-Za-z0-9_-]+ v[0-9][0-9.]*' | awk '{print $1}' | sort -u
}

# Rule 1 — ffmpeg / libav* / GStreamer / LAME name fragments (case-insensitive).
FRAGMENTS='ffmpeg|libav|gstreamer|gst-|lame'
# Rule 2 — any `-sys` binding: the tree must be pure Rust, and `-sys` is the
# crates.io convention for a native library binding however it is linked
# (dynamic, static, vendored, or embedded).
SYS='(^|[-_])sys([-_]|$)'
# Rule 3 — well-known native media libraries and their binding crates that
# carry neither a `-sys` suffix nor a forbidden fragment.
KNOWN='audiopus|libopus|libvorbis|libogg|libvpx|libsndfile|openh264|x264|x265|minimp3|opus|vorbis|speex|soundtouch|mp3lame-encoder'

if [ "${1:-}" = "-" ]; then
    tree=$(cat)
else
    if ! tree=$(cd "$ROOT" && cargo tree); then
        echo "audit: FAIL — cargo tree did not run" >&2
        exit 1
    fi
fi

names=$(printf '%s\n' "$tree" | extract_names)
if [ -z "$names" ]; then
    echo "audit: FAIL — no crates found in the given cargo tree output" >&2
    exit 1
fi

fragments=$(printf '%s\n' "$names" | grep -Ei -- "$FRAGMENTS" || true)
sys_crates=$(printf '%s\n' "$names" | grep -Ei -- "$SYS" || true)
known=$(printf '%s\n' "$names" | grep -Exi -- "$KNOWN" || true)

status=0
if [ -n "$fragments" ]; then
    printf 'audit: FAIL — ffmpeg/libav*/GStreamer/LAME-family crates:\n%s\n' "$fragments" >&2
    status=1
fi
if [ -n "$sys_crates" ]; then
    printf 'audit: FAIL — native -sys binding crates:\n%s\n' "$sys_crates" >&2
    status=1
fi
if [ -n "$known" ]; then
    printf 'audit: FAIL — known native media-library crates:\n%s\n' "$known" >&2
    status=1
fi

if [ "$status" -eq 0 ]; then
    printf 'audit: OK — %s crates, pure Rust only\n' \
        "$(printf '%s\n' "$names" | wc -l | tr -d ' ')"
fi
exit $status
