#!/usr/bin/env bash
# Print the p50 and p99 of each Criterion benchmark from its raw samples.
#
# Criterion reports the mean and a confidence interval. The project budgets
# are stated as p50 and p99, so this reads `sample.json` and divides each
# sample's total time by the iterations it contains.
set -euo pipefail

here=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(dirname -- "$here")
criterion="$root/target/criterion"

if [ ! -d "$criterion" ]; then
    echo "target/criterion: run cargo bench first" >&2
    exit 1
fi

printf '%-44s %8s %10s %10s %10s\n' benchmark samples p50_us p99_us max_us
while IFS= read -r sample; do
    name=${sample#"$criterion"/}
    name=${name%/new/sample.json}
    jq -r --arg name "$name" '
        .iters as $iters
        | .times as $times
        | [range(0; ($iters | length)) as $i | ($times[$i] / $iters[$i])]
        | sort as $s
        | ($s | length) as $n
        | [
            $name,
            $n,
            ($s[((($n * 0.50) | floor) | if . > $n - 1 then $n - 1 else . end)] / 1000),
            ($s[((($n * 0.99) | floor) | if . > $n - 1 then $n - 1 else . end)] / 1000),
            ($s[$n - 1] / 1000)
        ]
        | @tsv
    ' "$sample"
done < <(find "$criterion" -path '*/new/sample.json' | sort) |
    awk -F'\t' '{ printf "%-44s %8d %10.3f %10.3f %10.3f\n", $1, $2, $3, $4, $5 }'
