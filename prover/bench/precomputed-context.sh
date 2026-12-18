#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 2 ]]; then
    echo "usage: $0 <full-depth benchmark git ref> <new scratch directory>" >&2
    exit 2
fi
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
mkdir -- "$2"
git -C "$repo" archive "$1" | tar -xf - -C "$2"

# Only the exported context is changed. The host can precheck the same v4 wire
# with the normal relation since every default hash is byte-for-byte identical.
python3 - "$2/prover/crates/sdk-ext/src/accumulator.rs" <<'PY'
from hashlib import sha256
from pathlib import Path
import sys

source = Path(sys.argv[1])
old = """fn empty_hashes() -> [[u8; 32]; DEPTH + 1] {
    let mut table = [[0u8; 32]; DEPTH + 1];
    table[DEPTH] = EMPTY_TREE_ROOT;
    for depth in (0..DEPTH).rev() {
        table[depth] = node_hash(depth as u8, &table[depth + 1], &table[depth + 1]);
    }
    table
}"""
text = source.read_text()
if text.count(old) != 1:
    sys.exit("this optimization expects the grouped full-depth accumulator")

table = [bytes(32)]
for depth in range(255, -1, -1):
    table.append(sha256(bytes([1, depth]) + table[-1] * 2).digest())
words = ",\n".join("    [" + ", ".join(map(str, word)) + "]" for word in reversed(table))
source.with_name("benchmark_empty_hashes.in").write_text("[\n" + words + "\n]\n")
new = """fn empty_hashes() -> [[u8; 32]; DEPTH + 1] {
    include!("benchmark_empty_hashes.in")
}"""
source.write_text(text.replace(old, new))
PY
