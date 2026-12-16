#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 2 || ! -d $1 ]]; then
    echo "usage: $0 <evidence directory> <rsmt_bench binary>" >&2
    exit 2
fi
evidence=$(cd "$1" && pwd)
bench=$2
: "${BRIDGE_BENCH_ELF:?set the pinned or experimental guest ELF path}"

measure() {
    local name=$1 seconds=$2
    shift 2
    local available
    available=$(free -g | awk '/^Mem:/ { print $7 }')
    if (( available < 46 )); then
        printf 'skipped %s with %s GiB available\n' "$name" "$available" >&2
        return 75
    fi
    systemd-run --user --scope -p MemoryMax=40G -p MemorySwapMax=0 -p CPUWeight=50 \
        nice -n 10 python3 - "$evidence/$name.time.json" "$seconds" "$@" <<'PY'
import json
from pathlib import Path
import resource
import subprocess
import sys
import time

started = time.perf_counter()
result = subprocess.run(["timeout", "--kill-after=15s", sys.argv[2], *sys.argv[3:]])
usage = resource.getrusage(resource.RUSAGE_CHILDREN)
group = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines() if line.startswith("0::"))
peak = Path("/sys/fs/cgroup") / group.lstrip("/") / "memory.peak"
Path(sys.argv[1]).write_text(json.dumps({
    "seconds": time.perf_counter() - started,
    "peak_rss_kib": usage.ru_maxrss,
    "scope_peak_bytes": int(peak.read_text()) if peak.is_file() else None,
    "status": result.returncode,
}) + "\n")
sys.exit(result.returncode if result.returncode >= 0 else 128 - result.returncode)
PY
}

read -r -a histories <<< "${BRIDGE_BENCH_HISTORIES:-0 1024 1000000}"
read -r -a batches <<< "${BRIDGE_BENCH_BATCHES:-1 2 8 32 64 siblings}"
for history in "${histories[@]}"; do
    for batch in "${batches[@]}"; do
        name="h${history}-b${batch}"
        wire="${BRIDGE_BENCH_INPUTS:-$evidence}/$name.wire"
        if [[ -z ${BRIDGE_BENCH_INPUTS:-} ]]; then
            if ! measure "$name.host" 600s "$bench" fixture "$history" "$batch" "$wire" > "$evidence/$name.host.json"; then
                continue
            fi
        fi
        [[ -s $wire ]] || continue
        measure "$name.execute" 360s "$bench" execute "$BRIDGE_BENCH_ELF" "$wire" > "$evidence/$name.execute.json" || continue
    done
done
