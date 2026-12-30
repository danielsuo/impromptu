#!/usr/bin/env bash
# Build the embedded Rust `libimpromptu_mobile.a` staticlib (`impromptu_store` +
# `impromptu_ui` + C-FFI bridge) for iOS device / simulator and ensure the
# bundled `demo.sqlite` + content-hashed `ui-bundle/` are generated and verified.
#
# Invoked by the Impromptu.xcodeproj "Build Embedded Rust Runtime" build phase
# (before linking) or standalone via:
#   clients/mobile/ios/scripts/build_rust_phase.sh --target aarch64-apple-ios --out <DIR>
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
IOS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${IOS_DIR}/../../.." && pwd)"

EXPLICIT_TARGET=""
OUT_DIR=""
PROFILE=""
SKIP_BUNDLE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      [[ $# -ge 2 ]] || { echo "error: --target requires a Rust target triple" >&2; exit 2; }
      EXPLICIT_TARGET="$2"
      shift 2
      ;;
    --out)
      [[ $# -ge 2 ]] || { echo "error: --out requires a directory" >&2; exit 2; }
      OUT_DIR="$2"
      shift 2
      ;;
    --release)
      PROFILE="release"
      shift
      ;;
    --debug)
      PROFILE="debug"
      shift
      ;;
    --skip-bundle)
      SKIP_BUNDLE=1
      shift
      ;;
    --root)
      [[ $# -ge 2 ]] || { echo "error: --root requires a directory" >&2; exit 2; }
      REPO_ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    -h|--help)
      cat <<'EOF'
Usage: clients/mobile/ios/scripts/build_rust_phase.sh [--target <TRIPLE>] [--out <DIR>] [--release|--debug] [--skip-bundle] [--root <DIR>]

Cross-compiles clients/mobile/rust/ (`libimpromptu_mobile.a`) for iOS (`aarch64-apple-ios`,
`aarch64-apple-ios-sim`, or `x86_64-apple-ios`) and stages clients/mobile/bundle/{ui-bundle/,demo.sqlite}.
EOF
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

for extra_bin in "${HOME}/.cargo/bin" /opt/homebrew/bin /usr/local/bin; do
  if [[ -d "${extra_bin}" && ":${PATH}:" != *":${extra_bin}:"* ]]; then
    PATH="${extra_bin}:${PATH}"
  fi
done
export PATH

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo not found on PATH; install Rust via rustup to build libimpromptu_mobile.a." >&2
  exit 1
fi

if [[ -z "${PROFILE}" ]]; then
  if [[ "${CONFIGURATION:-Release}" == "Debug" ]]; then
    PROFILE="debug"
  else
    PROFILE="release"
  fi
fi

resolve_targets() {
  if [[ -n "${EXPLICIT_TARGET}" ]]; then
    echo "${EXPLICIT_TARGET}"
    return 0
  fi
  local platform="${PLATFORM_NAME:-iphoneos}"
  local archs="${ARCHS:-arm64}"
  local triples=()
  for arch in ${archs}; do
    case "${platform}:${arch}" in
      iphoneos:arm64*)
        triples+=("aarch64-apple-ios")
        ;;
      iphonesimulator:arm64*)
        triples+=("aarch64-apple-ios-sim")
        ;;
      iphonesimulator:x86_64)
        triples+=("x86_64-apple-ios")
        ;;
      *)
        echo "error: unsupported iOS platform/arch combination '${platform}:${arch}'." >&2
        exit 1
        ;;
    esac
  done
  printf '%s\n' "${triples[@]}"
}

export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-17.5}"
MANIFEST="${REPO_ROOT}/clients/mobile/rust/Cargo.toml"
CARGO_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/clients/mobile/rust/target}"
[[ -n "${OUT_DIR}" ]] || OUT_DIR="${BUILT_PRODUCTS_DIR:-${IOS_DIR}/build/rust}"
mkdir -p "${OUT_DIR}"

if [[ "${IMP_SKIP_RUST_BUILD:-0}" != "1" ]]; then
  CARGO_FLAGS=(--manifest-path "${MANIFEST}" --lib --target-dir "${CARGO_DIR}")
  if [[ "${PROFILE}" == "release" ]]; then
    CARGO_FLAGS+=(--release)
  fi

  BUILT_LIBS=()
  while IFS= read -r triple; do
    [[ -n "${triple}" ]] || continue
    if command -v rustup >/dev/null 2>&1; then
      if ! rustup target list --installed | grep -qx "${triple}"; then
        echo "[ios-rust] Installing Rust target ${triple}..."
        rustup target add "${triple}"
      fi
    fi
    echo "[ios-rust] Building libimpromptu_mobile.a (${triple}, ${PROFILE})..."
    # Xcode exports SDKROOT pointing at the iOS/Simulator SDK in Run Script
    # phases; unset it so host build scripts and proc-macros do not inherit the
    # iOS SDK (rustc, cc-rs, and aws-lc-sys resolve the target SDK directly).
    env -u SDKROOT cargo build "${CARGO_FLAGS[@]}" --target "${triple}"
    lib_path="${CARGO_DIR}/${triple}/${PROFILE}/libimpromptu_mobile.a"
    if [[ ! -s "${lib_path}" ]]; then
      echo "error: expected static archive missing: ${lib_path}" >&2
      exit 1
    fi
    BUILT_LIBS+=("${lib_path}")
  done < <(resolve_targets)

  DEST_LIB="${OUT_DIR}/libimpromptu_mobile.a"
  if [[ "${#BUILT_LIBS[@]}" -eq 1 ]]; then
    cp -f "${BUILT_LIBS[0]}" "${DEST_LIB}"
  else
    lipo -create "${BUILT_LIBS[@]}" -output "${DEST_LIB}"
  fi
  echo "[ios-rust] Staged ${DEST_LIB}"
fi

if [[ "${SKIP_BUNDLE}" == "0" ]]; then
  BUNDLE_DIR="${REPO_ROOT}/clients/mobile/bundle"
  if [[ "${IMP_SKIP_BUNDLE_SYNC:-0}" == "1" ]]; then
    if [[ ! -s "${BUNDLE_DIR}/demo.sqlite" || ! -s "${BUNDLE_DIR}/ui-bundle/ui-bundle-manifest.json" ]]; then
      echo "error: IMP_SKIP_BUNDLE_SYNC=1 set, but ${BUNDLE_DIR}/{demo.sqlite,ui-bundle/ui-bundle-manifest.json} is missing." >&2
      exit 1
    fi
    echo "[ios-rust] Reusing pre-verified ${BUNDLE_DIR}/{ui-bundle,demo.sqlite}"
  else
    echo "[ios-rust] Syncing clients/mobile/bundle/{ui-bundle,demo.sqlite}..."
    env -u SDKROOT CARGO_TARGET_DIR="${CARGO_DIR}" bash "${REPO_ROOT}/clients/mobile/scripts/sync_bundle.sh" \
      --root "${REPO_ROOT}" \
      --out "${BUNDLE_DIR}" \
      --skip-frontend-build \
      --skip-zone-a
  fi
fi
