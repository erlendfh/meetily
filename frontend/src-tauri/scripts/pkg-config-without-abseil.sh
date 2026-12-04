#!/bin/sh
# pkg-config front end used for every cargo build (see .cargo/config.toml [env] PKG_CONFIG).
#
# webrtc-audio-processing-sys (bundled) asks pkg-config for abseil. If Homebrew's abseil is
# installed, both its meson build and its wrapper link /opt/homebrew/.../libabsl_*.dylib, and the
# signed app dies at launch (dyld: library missing / different Team IDs). Reporting every absl_*
# package as absent makes meson build its pinned abseil subproject statically instead.
# All other queries go to the real pkg-config unchanged.
for arg in "$@"; do
  case "$arg" in
    absl_*) exit 1 ;;
  esac
done
real=$(command -v pkgconf || command -v pkg-config) || exit 1
exec "$real" "$@"
