# fleet-sim-rs

**Lock-free concurrent fleet cancellation simulator using conservation law γ + η = C.**

## Performance

| Operation | Throughput |
|-----------|-----------|
| Conservation audit (262K signals) | **561M sig/s** |
| 1M agent simulation | **19.9ms** (99.93% cancellation) |
| Monte Carlo (10K fleet × 100K trials) | **151ms** |

## Architecture

- **rayon** data parallelism across all 20 hardware threads
- Cache-line aligned `TernarySignal` structs (64-byte alignment, no false sharing)
- Lock-free atomic accumulators (Relaxed ordering for counter aggregation)
- xorshift RNG (thread-local, no contention)

## Quick Start

```bash
cargo run --release
```

## Conservation Law

For n agents emitting ternary signals {-1, 0, +1}:

```
γ + η = C  (Shannon chain rule: H(X) = I(X;G) + H(X|G))
δ(n) = (1/√n)(1 - 3/(2n))
Cancellation = 1 - δ(n)
```

At n=50: 86.3% cancellation. At n=1,000,000: 99.93% cancellation.

## License

MIT
