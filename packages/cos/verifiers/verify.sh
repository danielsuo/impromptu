#!/bin/sh
set -eu
PKG_DIR=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
IMP_BIN=${IMP_BIN:-imp}
exec "$IMP_BIN" pkg validate "$PKG_DIR" --ring ring1a --strict
