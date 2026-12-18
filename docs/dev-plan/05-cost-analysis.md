# 05 — Historical cost analysis

Tron support was removed; the last state is tag `pre-tron-removal`.

## 5. Off-chain proving cost

Proving is an off-chain compute cost. Per
burn-batch, one Groth16 proof is generated regardless of N (the relation is
batch-shaped). Measured cycle counts (SP1 `execute`):

| Batch | RISC-V cycles |
|---|---:|
| B=1 | 2,402,300 |
| B=2 | 4,760,367 (≈ linear, ~2.36M/burn) |

> Updated after the accumulator was reworked into a depth-256 sparse Merkle tree
> (the prior radix tree was unsound for ≥2-element trees). The 256-deep hash folds
> raised cycles ~2.6× (B=1 was 0.92M, B=2 1.80M). Optimizable (memoize the
> empty-subtree table per batch, compress witnesses), but correctness first.

The proof itself is STARK → recursion → shrink → **Groth16 wrap**; the wrap is a
large fixed cost (the v6.1.0 circuit) independent of N.

**Two proving options:**
- **Local CPU** (what M3/M4 used): ~**50–60 min/proof** on an 8-core / 16 GB Mac,
  single-worker. Memory peaks ~85–89% and can OOM (needs a retry). Throughput
  ≈ 1 proof/hour/machine; effectively free in $ (electricity) but a hard
  **latency/throughput bottleneck** — unusable for production volume.
- **SP1 prover network / a GPU prover** (recommended for production): prices by
  proving units (≈ cycles) plus the Groth16 wrap. At ~2.4–4.8M cycles per batch
  this is a small per-batch $ cost and removes the latency/OOM bottleneck. Exact
  $/proof depends on the provider's current rate (parameter — get a quote);
  budget it as a **fixed per-batch** cost amortized over N burns, same `1/N`
  shape as the on-chain verify.

For batches, proving cost per burn = `(wrap + ~2.36M·N PGU) / N` → dominated by the
fixed wrap at small N, approaching the linear ~2.36M-cycle/burn term at large N.

## EVM settlement estimates

The earlier Sepolia deployment measurements are recorded in [09 — Ethereum Sepolia deployment](09-ethereum-sepolia.md). Measure the target vault and multiply its gas usage by the effective gas price to estimate settlement cost. A batch amortizes the fixed proof verification and off-chain proving cost across its returns.
