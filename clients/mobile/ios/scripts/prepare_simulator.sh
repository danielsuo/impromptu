#!/usr/bin/env bash
# Boot an iOS Simulator and wait until it is quiet enough to run UI tests.
#
# `simctl bootstatus` returns while widgets, wallpapers and system services are still starting. On a
# small CI Mac that work starves WebKit, and whichever test is running then stalls or fails.
set -euo pipefail

UDID="${1:?usage: prepare_simulator.sh <simulator-udid>}"
MAX_WAIT_S="${IMP_SIM_IDLE_MAX_WAIT_S:-300}"
MIN_IDLE_PCT=60
NEEDED=3

xcrun simctl boot "${UDID}" 2>/dev/null || true
xcrun simctl bootstatus "${UDID}" -b

quiet=0
while ((SECONDS < MAX_WAIT_S)); do
  # The second sample covers the last 5 s; the first is an average since startup.
  idle="$(top -l 2 -s 5 -n 0 | awk '/^CPU usage/ { v = $7 } END { print int(v) }')"
  echo "[ios-sim] ${SECONDS}s: CPU ${idle}% idle, load $(sysctl -n vm.loadavg)"
  if ((idle >= MIN_IDLE_PCT)); then quiet=$((quiet + 1)); else quiet=0; fi
  if ((quiet >= NEEDED)); then
    echo "[ios-sim] Simulator is ready"
    exit 0
  fi
done
echo "::warning::The simulator was still busy after ${MAX_WAIT_S}s; running the tests anyway"
