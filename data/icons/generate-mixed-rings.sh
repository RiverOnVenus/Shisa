#!/usr/bin/env bash
# Generate the split-ring tray icons shown when concealed apps that need the
# password and apps that are password-free exist at the same time.
#
# shisa-tray-mixed-N-symbolic.svg has an amber arc of N/8 of the ring,
# starting at the top and running clockwise, and a blue arc for the rest.
# The agent picks N in `mixed_ring_step` (crates/shisa-agent/src/main.rs).
# Changing STEPS here means changing MIXED_RING_STEPS there too.
#
# Run from anywhere: data/icons/generate-mixed-rings.sh
set -euo pipefail

STEPS=8
AMBER='#e5a50a'
BLUE='#3b82f6'
here=$(cd "$(dirname "$0")" && pwd)

# Print the point at step k of STEPS on the ring, clockwise from the top.
point() {
    awk -v k="$1" -v n="$STEPS" 'BEGIN {
        r = 6.05; t = 2 * atan2(0, -1) * k / n
        printf "%.3f %.3f", 8 + r * sin(t), 8 - r * cos(t)
    }'
}

for size in 16 22; do
    for ((k = 1; k < STEPS; k++)); do
        top=$(point 0)
        split=$(point "$k")
        amber_large=$((2 * k > STEPS ? 1 : 0))
        blue_large=$((2 * k < STEPS ? 1 : 0))
        cat >"$here/${size}x${size}/shisa-tray-mixed-$k-symbolic.svg" <<EOF
<svg xmlns="http://www.w3.org/2000/svg" width="$size" height="$size" viewBox="0 0 16 16">
  <title>Shisa</title>
  <style id="current-color-scheme">.ColorScheme-Text { color: #212320; }</style>
  <g fill="none" stroke-width="1.5">
    <path d="M$top A6.05 6.05 0 $amber_large 1 $split" stroke="$AMBER"/>
    <path d="M$split A6.05 6.05 0 $blue_large 1 $top" stroke="$BLUE"/>
  </g>
  <g class="ColorScheme-Text" fill="currentColor" stroke-linejoin="round">
    <circle cx="8" cy="7" r="1.9"/>
    <path d="M7.45 8.254L8.55 8.254L8.725 11.6L7.275 11.6Z"/>
  </g>
</svg>
EOF
    done
done
