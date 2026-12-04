#!/bin/bash
# Fail if a Mach-O binary loads a library from outside macOS or the app bundle.
# A dylib picked up from the build machine (e.g. Homebrew abseil via pkg-config) links fine and
# passes unsigned test runs, but the signed app aborts at launch on dyld library validation, and
# other Macs do not have the file at all.
# usage: assert-macos-system-dylibs.sh BINARY [BINARY ...]
set -euo pipefail
status=0
for binary in "$@"; do
    # First line of otool -L is the binary itself; the rest are load commands.
    external=$(otool -L "$binary" | tail -n +2 | awk '{ print $1 }' \
        | grep -v -E '^(/System/|/usr/lib/|@rpath/|@executable_path/|@loader_path/)' || true)
    if [[ -n "$external" ]]; then
        echo "$binary links libraries that are not part of macOS or the bundle:" >&2
        echo "$external" | sed 's/^/  /' >&2
        status=1
    else
        echo "$binary: links only system and bundled libraries"
    fi
done
exit "$status"
