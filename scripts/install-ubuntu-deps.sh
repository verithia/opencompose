#!/usr/bin/env bash
# Install distribution packages on GitHub's Ubuntu images. Unrelated vendor
# feeds on the runner must not decide whether a Rust shard can start.
set -euo pipefail

case "${1:-}" in
  desktop|bundle)
    packages=(libdbus-1-dev libasound2-dev libgtk-3-dev libwebkit2gtk-4.1-dev
              libjavascriptcoregtk-4.1-dev libsoup-3.0-dev pkg-config)
    if [[ $1 == bundle ]]; then
      packages+=(build-essential libayatana-appindicator3-dev librsvg2-dev
                 libxdo-dev libssl-dev libfuse2 patchelf file xvfb xauth dbus)
    fi
    ;;
  lsp) packages=(pkg-config) ;;
  fonts) packages=(fonts-noto-cjk) ;;
  *) echo "Usage: $0 desktop|bundle|lsp|fonts" >&2; exit 2 ;;
esac

sources=/etc/apt/sources.list.d/ubuntu.sources
if [[ ! -s $sources ]]; then
  sources=/etc/apt/sources.list
  grep -Eq '^deb[[:space:]]' "$sources" || { echo "Missing Ubuntu package sources" >&2; exit 1; }
fi
apt=(sudo apt-get -o "Dir::Etc::sourcelist=$sources" -o Dir::Etc::sourceparts=-)
"${apt[@]}" update
"${apt[@]}" install -y "${packages[@]}"
