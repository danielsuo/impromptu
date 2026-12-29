#!/bin/sh
# Validates packages/cos with `imp pkg validate --ring ring1a --strict` after
# copying runfiles into a regular-file temp directory (dereferencing symlinks).
set -eu

IMP_BIN_ARG=${1:?usage: pkg_validate_test.sh <imp-bin> <package.toml>}
PKG_TOML_ARG=${2:?usage: pkg_validate_test.sh <imp-bin> <package.toml>}

case "$IMP_BIN_ARG" in
  /*) IMP_BIN="$IMP_BIN_ARG" ;;
  *) IMP_BIN="$(pwd)/$IMP_BIN_ARG" ;;
esac

SRC_DIR=$(CDPATH= cd -- "$(dirname -- "$PKG_TOML_ARG")" && pwd)
TMP_BASE=${TEST_TMPDIR:-${TMPDIR:-/tmp}}
STAGE_DIR=$(mktemp -d "$TMP_BASE/cos-pkg-validate.XXXXXX")
trap 'rm -rf "$STAGE_DIR"' EXIT

for rel in \
  package.toml \
  protocol/PROTOCOL.md \
  protocol/policy.overlay.json \
  skill/cos/SKILL.md \
  state/schemas/commitment.schema.json \
  state/schemas/draft.schema.json \
  state/schemas/event.schema.json \
  state/schemas/loop_def.schema.json \
  state/schemas/loop_run.schema.json \
  state/schemas/trigger_def.schema.json \
  ui/cos.css \
  ui/cos.view.json \
  ui/cos_api.ts \
  ui/cos_cockpit.ts \
  ui/cos_model.ts \
  ui/dist/cos_api.js \
  ui/dist/cos_cockpit.js \
  ui/dist/cos_model.js \
  ui/dist/index.js \
  ui/index.ts \
  ui/plugin.toml \
  ui/tsconfig.json \
  ui/types.gen.d.ts \
  verifiers/verify.sh; do
  mkdir -p "$STAGE_DIR/$(dirname -- "$rel")"
  cp -L "$SRC_DIR/$rel" "$STAGE_DIR/$rel"
done
chmod +x "$STAGE_DIR/verifiers/verify.sh"

IMP_BIN="$IMP_BIN" "$STAGE_DIR/verifiers/verify.sh"
