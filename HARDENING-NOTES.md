# Production Hardening Notes — fleet-sim-rs (round 4, 2026-07-11)

This file records the verified audit findings behind the hardening commits on
`production-round4-2026-07-11`. It is written **after** running the code and
checking the numbers, not from the README.

## Baseline (before fixes)

- `cargo build` → 1 warning (`field agent_id is never read`).
- `cargo fmt --check` → **fails** (file was not formatted).
- `cargo clippy` → same 1 dead-code warning.
- `cargo test` → **no tests exist** (compiles an empty harness only).
- `.github/workflows/` → **absent** (no CI).

## Verified findings

### 1. Theoretical model uses the wrong leading constant (real math bug)

`delta_theory(n) = (1/√n)(1 - 3/(2n))` claims to predict the residual
`δ = E[|Σsignals|]/n`. It does not. Plotting the *measured* residual against
this formula shows a constant ~35% error that does **not** shrink with `n`:

| n        | code formula | measured  | code error% |
|----------|--------------|-----------|-------------|
| 50       | 0.137179     | 0.091824  | 33.1%       |
| 1000     | 0.031575     | 0.020632  | 34.7%       |
| 10000    | 0.009999     | 0.006519  | 34.8%       |
| 1000000  | 0.001000     | 0.000672  | 32.8%       |

The product `measured × √n` converges to **0.6515 = 2/√(3π)**. That is exactly
the CLT prediction for `E[|ΣX|]/n` where each `X` is uniform on {-1, 0, +1}
(Var[X] = 2/3):  `E[|ΣX|] ≈ √(2/π)·√(2n/3) = (2/√(3π))·√n`, so
`δ(n) = (2/√(3π))/√n`. The code's leading constant is `1.0`; it must be
`2/√(3π) ≈ 0.6515`. The README's claim that theory and measurement agree
"within fractions of a percent" is currently false and becomes true after the
fix. The README's quoted "Cancellation at N" values are actually the *wrong
theory* numbers presented as measurements.

### 2. RNG seeds collide across parallel trials (real correctness bug)

`xorshift::XorShift::new()` seeds only from `SystemTime::subsec_nanos()`. In
`monte_carlo`, a new RNG is constructed inside a `rayon` `for_each` for *every
trial*. Trials launched in the same nanosecond on different worker threads get
identical seeds → identical streams. With 100k trials across the thread pool
this breaks the README's stated assumption ("each trial independent"). Fix:
seed each trial from a well-mixed mix of a base seed and the trial index.

### 3. RNG is mislabeled in docs

`STORY.md` claims "Xorshift128+ (same as V8's `Math.random`)" and a "128-bit
state". The code is actually **xorshift64** (single `u64`, shifts 13/7/17).
Fix: implement real xorshift128+ (128-bit state) with SplitMix64 seeding so the
claim becomes true, and so statistical quality improves.

### 4. "i64 accumulation" claim is false

`STORY.md` says accumulation is `i64`. The code accumulates `raw_sum: f64`.
(f64 is fine for ≤1M terms — no precision loss below 2^53 — so this is a doc
error, not a runtime bug.)

### 5. Conservation audit is a tautology, oversold as information theory

`STORY.md` presents the conservation audit as Shannon's chain rule with
γ = mutual information I(X;G), η = conditional entropy H(X|G), C = entropy
H(X), and "error consistently below 10⁻¹⁰". In reality the code computes
`gamma = |valence|·magnitude`, `eta = (1-|valence|)·magnitude`, so
`gamma + eta == magnitude` **by construction** for every signal, and the code
computes **no error at all**. It is a magnitude-partition invariant, not an
information-theoretic identity. Fix: label it honestly (a structural invariant
used as a rayon throughput + numerical-stability benchmark), and add an actual
invariant check + test so the "audit" verifies something real.

### 6. "Scaling law n^0.863" is not computed

`STORY.md` claims a fitted scaling law. No fit code exists. The true scaling of
the residual is δ ~ n^{-1/2} (CLT), i.e. cancellation = 1 − O(1/√n). Fix the
doc.

### 7. No tests, no CI, unformatted, dead-code warning

Add a real `#[cfg(test)]` suite, add a GitHub Actions CI, run `cargo fmt`, and
remove the unused `agent_id` field (or use it).

## Fix plan (one commit per item, each verified before push)

- **A** — RNG: real xorshift128+ + SplitMix64 + per-trial seed; drop dead
  `agent_id`; `cargo fmt`.
- **B** — `delta_theory`: correct leading constant `2/√(3π)`.
- **C** — Test suite + honest `conservation_error` invariant in code.
- **D** — CI workflow.
- **E** — Honest README/STORY + `.gitignore` (keep `Cargo.lock` for a binary).
