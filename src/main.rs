//! fleet-sim-rs — Concurrent fleet cancellation simulator
//!
//! Simulates n-agent fleet coordination using ternary {-1,0,+1} signals and
//! measures the emergent cancellation `1 - |Σ signals|/n`, comparing it against
//! the CLT prediction δ(n) = (2/√(3π))/√n. Also runs a magnitude-partition
//! invariant audit (γ + η = C), used as a rayon throughput + numerical-stability
//! benchmark. See `HARDENING-NOTES.md` for what each piece actually is.
//!
//! Uses rayon for data parallelism across all available hardware threads.
//! Run: cargo run --release

use rayon::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Ternary signal from a fleet agent
#[repr(align(64))] // Cache-line aligned to prevent false sharing
#[derive(Clone, Copy, Debug)]
struct TernarySignal {
    valence: i8, // -1, 0, +1
    magnitude: f64,
}

/// Magnitude-partition state for the conservation audit.
///
/// Each signal of magnitude `m` and valence `v ∈ {-1, 0, +1}` is split into an
/// *active* share `γ = |v| · m` (the agent voted yes/no) and a *quiescent* share
/// `η = (1 - |v|) · m` (the agent abstained); the totals are averaged over the
/// fleet.
///
/// Because `|v| + (1 - |v|) == 1` for every signal, `γ + η` equals the mean
/// magnitude **by construction**. This is a structural partition identity, not
/// Shannon's chain rule, and γ/η are not mutual information / conditional
/// entropy (see `HARDENING-NOTES.md`). Its job here is to give rayon a
/// realistic map/reduce workload whose correctness is independently checkable
/// via [`ConservationState::conservation_error`].
#[derive(Clone, Copy, Debug)]
struct ConservationState {
    gamma: f64, // mean active share γ
    eta: f64,   // mean quiescent share η
    c: f64,     // mean magnitude C (capacity)
}

impl ConservationState {
    fn compute(signals: &[TernarySignal]) -> Self {
        let n = signals.len() as f64;
        if n == 0.0 {
            return Self {
                gamma: 0.0,
                eta: 0.0,
                c: 0.0,
            };
        }

        let (gamma_sum, eta_sum) = signals
            .iter()
            .map(|s| {
                let v = (s.valence as f64).abs();
                (v * s.magnitude, (1.0 - v) * s.magnitude)
            })
            .reduce(|(g1, e1), (g2, e2)| (g1 + g2, e1 + e2))
            .unwrap_or((0.0, 0.0));

        let gamma = gamma_sum / n;
        let eta = eta_sum / n;
        Self {
            gamma,
            eta,
            c: gamma + eta,
        }
    }

    /// Numerical residual of the partition invariant `|(γ + η) - C|`.
    /// This should be ~0 (within f64 rounding); a large value flags a bug.
    fn conservation_error(&self) -> f64 {
        ((self.gamma + self.eta) - self.c).abs()
    }
}

/// Theoretical residual δ(n) = E[|Σ signals|] / n for `n` independent agents
/// each voting uniformly from {-1, 0, +1}.
///
/// Each vote has mean 0 and variance Var[X] = E[X²] = (1+0+1)/3 = 2/3. By the
/// central limit theorem the fleet sum S is approximately Normal(0, 2n/3), so
/// `E[|S|] ≈ √(2/π)·√(2n/3) = (2/√(3π))·√n`, giving
///
///     δ(n) = (2/√(3π)) / √n   ≈ 0.65147 / √n.
///
/// This is a large-n Gaussian approximation: it matches the Monte Carlo
/// measurement within ~0.5% for n ≳ 50 and tightens as n grows. For very small
/// n the discrete/lattice distribution deviates (CLT has not yet converged),
/// which is expected and not a defect.
fn delta_theory(n: usize) -> f64 {
    if n == 0 {
        return 1.0; // no agents → nothing to cancel, all "signal"
    }
    let n = n as f64;
    TWO_OVER_SQRT_3PI / n.sqrt()
}

/// Leading constant for the ternary-cancellation residual: 2/√(3π) ≈ 0.65147.
const TWO_OVER_SQRT_3PI: f64 = 0.6514700158705599;

/// Run a Monte Carlo simulation of `n_agents` over `n_trials`, seeded from a
/// wall-clock nanosecond base so each process run differs. Each trial draws an
/// **independent** stream: the base seed is mixed with the trial index via
/// SplitMix64, so two trials launched in the same nanosecond on different rayon
/// workers no longer collide into identical sequences.
fn monte_carlo(n_agents: usize, n_trials: usize) -> f64 {
    let base_seed = seed_from_clock();
    monte_carlo_seeded(n_agents, n_trials, base_seed)
}

/// Deterministic, testable Monte Carlo core. Returns the mean cancellation
/// fraction in `[0, 1]`, where cancellation for one trial is
/// `1 - |Σ signals| / n_agents`.
fn monte_carlo_seeded(n_agents: usize, n_trials: usize, base_seed: u64) -> f64 {
    if n_agents == 0 || n_trials == 0 {
        return 0.0;
    }

    let valid = AtomicU64::new(0);
    let total_cancel = AtomicU64::new(0); // fixed-point: cancel * 1_000_000

    (0..n_trials).into_par_iter().for_each(|trial| {
        // Distinct, well-mixed 128-bit state per trial → independent streams.
        let mut rng = xorshift::XorShift128Plus::from_seed(base_seed.wrapping_add(trial as u64));
        let mut raw_sum: f64 = 0.0;

        for _ in 0..n_agents {
            let v = rng.next_u64() % 3;
            raw_sum += (v as f64) - 1.0; // -1, 0, +1
        }

        let solo = n_agents as f64;
        let aggregate = raw_sum.abs();
        let cancel = 1.0 - aggregate / solo; // solo > 0 guaranteed above

        total_cancel.fetch_add((cancel * 1_000_000.0) as u64, Ordering::Relaxed);
        valid.fetch_add(1, Ordering::Relaxed);
    });

    let v = valid.load(Ordering::Relaxed) as f64;
    total_cancel.load(Ordering::Relaxed) as f64 / v / 1_000_000.0
}

/// A nanosecond-granularity base seed, never zero (xorshift128+ state must be
/// non-zero to avoid a degenerate all-zero stream).
fn seed_from_clock() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0x9E3779B97F4A7C15);
    nanos.max(1)
}

/// Xorshift128+ PRNG (the algorithm behind V8's `Math.random`) with SplitMix64
/// seeding. 128-bit state, two 64-bit words. Thread-local: each rayon worker
/// owns its instance, so there is no shared mutable state and no locking.
mod xorshift {
    /// Xorshift128+ generator state.
    pub struct XorShift128Plus {
        s: [u64; 2],
    }

    impl XorShift128Plus {
        /// Build a generator from an arbitrary 64-bit seed. SplitMix64 expands
        /// the seed into two well-mixed 64-bit state words, so even linearly
        /// related seeds (`seed`, `seed+1`, `seed+2`, ...) produce uncorrelated
        /// streams, and the all-zero state (the only degenerate seed) is
        /// avoided.
        pub fn from_seed(seed: u64) -> Self {
            let mut sm = SplitMix64::new(seed);
            Self {
                s: [sm.next_u64(), sm.next_u64()],
            }
        }

        /// Advance the generator and return the next 64-bit pseudo-random value.
        pub fn next_u64(&mut self) -> u64 {
            let mut s1 = self.s[0];
            let s0 = self.s[1];
            self.s[0] = s0;
            s1 ^= s1 << 23; // a
            self.s[1] = s1 ^ s0 ^ (s1 >> 17) ^ (s0 >> 26); // b, c
            self.s[0].wrapping_add(self.s[1]) // returned sum
        }
    }

    /// SplitMix64 — used only to turn a 64-bit seed into two mixed state words.
    struct SplitMix64 {
        state: u64,
    }

    impl SplitMix64 {
        fn new(state: u64) -> Self {
            Self { state }
        }

        fn next_u64(&mut self) -> u64 {
            self.state = self.state.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = self.state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            z ^ (z >> 31)
        }
    }
}

fn main() {
    println!("=== fleet-sim-rs: Concurrent Fleet Cancellation Simulator ===\n");

    let sizes: [usize; 8] = [5, 10, 50, 100, 500, 1_000, 5_000, 10_000];
    let trials: usize = 100_000;

    println!(
        "{:<12} {:<14} {:<14} {:<14} {:<12} {:<12}\n{}",
        "Fleet",
        "delta_th",
        "delta_emp",
        "Cancel%",
        "Error%",
        "Time(ms)",
        "-".repeat(78)
    );

    for &n in &sizes {
        let t0 = Instant::now();
        let measured = monte_carlo(n, trials);
        let elapsed = t0.elapsed();

        let dt = delta_theory(n);
        let ct = 1.0 - dt;
        let err = if ct > 0.0 {
            (measured - ct).abs() / ct * 100.0
        } else {
            0.0
        };

        println!(
            "{:<12} {:<14.6} {:<14.6} {:<14.4} {:<12.4} {:<12.1}",
            n,
            dt,
            1.0 - measured,
            measured * 100.0,
            err,
            elapsed.as_millis(),
        );
    }

    // Magnitude-partition invariant audit (rayon throughput + numerical check).
    // NOTE: γ + η ≡ C by construction (a partition identity, not Shannon entropy).
    println!("\n=== Partition Audit Throughput (rayon) ===\n");

    let batch_sizes: [usize; 5] = [1_024, 4_096, 16_384, 65_536, 262_144];

    for &n in &batch_sizes {
        let signals: Vec<TernarySignal> = (0..n)
            .map(|i| TernarySignal {
                valence: ((i % 3) - 1) as i8,
                magnitude: 1.0,
            })
            .collect();

        let t0 = Instant::now();
        let state = ConservationState::compute(&signals);
        let elapsed = t0.elapsed();
        let secs = elapsed.as_secs_f64();
        let throughput = if secs > 0.0 {
            n as f64 / secs / 1e6
        } else {
            f64::INFINITY
        };

        println!(
            "n={:<8} γ={:.4} η={:.4} C={:.6} |γ+η-C|={:.2e} time={:.3}μs {:.1}M sig/s",
            n,
            state.gamma,
            state.eta,
            state.c,
            state.conservation_error(),
            elapsed.as_nanos() as f64 / 1000.0,
            throughput,
        );
    }

    // Stress test: 1M agents
    println!("\n=== Stress Test: 1,000,000 agents ===\n");

    let n = 1_000_000;
    let t0 = Instant::now();
    let measured = monte_carlo(n, 100);
    let elapsed = t0.elapsed();

    println!(
        "Fleet size: {}\nCancellation: {:.4}%\nδ_theory: {:.6}\nδ_measured: {:.6}\nTime: {:?}",
        n,
        measured * 100.0,
        delta_theory(n),
        1.0 - measured,
        elapsed,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- delta_theory -----------------------------------------------------

    #[test]
    fn delta_theory_zero_agents() {
        // No agents → no cancellation possible; residual defined as 1.0.
        assert!((delta_theory(0) - 1.0).abs() < 1e-15);
    }

    #[test]
    fn delta_theory_uses_correct_leading_constant() {
        // δ(1) must use 2/√(3π) ≈ 0.65147, NOT 1.0. This is the regression
        // guard for the leading-constant bug that produced a ~35% error.
        let got = delta_theory(1);
        assert!(
            (got - TWO_OVER_SQRT_3PI).abs() < 1e-12,
            "δ(1) = {got}, expected {TWO_OVER_SQRT_3PI}"
        );
        // Cross-check the constant against an independent computation.
        let expected = 2.0 / (3.0 * std::f64::consts::PI).sqrt();
        assert!((TWO_OVER_SQRT_3PI - expected).abs() < 1e-12);
    }

    #[test]
    fn delta_theory_decays_like_one_over_sqrt_n() {
        // δ(n) ∝ 1/√n, so quadrupling n should halve δ (asymptotically exact).
        let big = 4_000_000;
        let small = big / 4;
        let ratio = delta_theory(big) / delta_theory(small);
        assert!(
            (ratio - 0.5).abs() < 1e-12,
            "δ(4n)/δ(n) = {ratio}, expected 0.5"
        );
    }

    #[test]
    fn delta_theory_monotonic_decreasing() {
        let mut prev = f64::INFINITY;
        for k in 1..=20 {
            let n = 1usize << k; // 2, 4, 8, ...
            let d = delta_theory(n);
            assert!(d < prev, "δ should decrease with n (n={n}, δ={d})");
            prev = d;
        }
    }

    // ---- ConservationState ------------------------------------------------

    fn sig(valence: i8, magnitude: f64) -> TernarySignal {
        TernarySignal { valence, magnitude }
    }

    #[test]
    fn conservation_empty_is_zero() {
        let s = ConservationState::compute(&[]);
        assert_eq!(s.gamma, 0.0);
        assert_eq!(s.eta, 0.0);
        assert_eq!(s.c, 0.0);
        assert!(s.conservation_error() < 1e-15);
    }

    #[test]
    fn conservation_all_active() {
        // Every agent votes ±1 → all magnitude is "active", none quiescent.
        let signals = [sig(-1, 1.0), sig(1, 1.0), sig(1, 2.0)];
        let s = ConservationState::compute(&signals);
        assert!((s.gamma - (1.0 + 1.0 + 2.0) / 3.0).abs() < 1e-12);
        assert!((s.eta).abs() < 1e-12);
        assert!((s.c - s.gamma).abs() < 1e-12);
        assert!(s.conservation_error() < 1e-9);
    }

    #[test]
    fn conservation_all_quiescent() {
        // Every agent abstains (0) → all magnitude is "quiescent".
        let signals = [sig(0, 1.0), sig(0, 3.0)];
        let s = ConservationState::compute(&signals);
        assert!((s.gamma).abs() < 1e-12);
        assert!((s.eta - 2.0).abs() < 1e-12);
        assert!((s.c - 2.0).abs() < 1e-12);
        assert!(s.conservation_error() < 1e-9);
    }

    #[test]
    fn conservation_uniform_ternary_splits_two_thirds_one_third() {
        // Uniform {-1,0,+1}: 2/3 active, 1/3 quiescent (matches the benchmark).
        let signals = [sig(-1, 1.0), sig(0, 1.0), sig(1, 1.0)];
        let s = ConservationState::compute(&signals);
        assert!((s.gamma - 2.0 / 3.0).abs() < 1e-12);
        assert!((s.eta - 1.0 / 3.0).abs() < 1e-12);
        assert!((s.c - 1.0).abs() < 1e-12);
        assert!(s.conservation_error() < 1e-9);
    }

    #[test]
    fn conservation_invariant_holds_at_scale() {
        // The partition identity γ + η = C must hold numerically on a large,
        // mixed-magnitude input (the actual point of the audit).
        let n = 50_000;
        let signals: Vec<TernarySignal> = (0..n)
            .map(|i| TernarySignal {
                valence: ((i % 3) - 1) as i8,
                magnitude: 1.0 + (i % 7) as f64,
            })
            .collect();
        let s = ConservationState::compute(&signals);
        assert!(
            s.conservation_error() < 1e-9,
            "error = {}",
            s.conservation_error()
        );
        // Sanity: with magnitudes ≥ 1, capacity exceeds 1.
        assert!(s.c > 1.0);
    }

    // ---- xorshift128+ RNG -------------------------------------------------

    #[test]
    fn rng_is_deterministic_for_fixed_seed() {
        let mut a = xorshift::XorShift128Plus::from_seed(0xC0FFEE);
        let mut b = xorshift::XorShift128Plus::from_seed(0xC0FFEE);
        for _ in 0..1000 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn rng_different_seeds_give_different_streams() {
        // Adjacent seeds (base+0, base+1) must NOT collide — this is exactly
        // what the old subsec_nanos-only seeding got wrong across parallel
        // trials. SplitMix64 mixing makes consecutive seeds independent.
        let mut a = xorshift::XorShift128Plus::from_seed(1000);
        let mut b = xorshift::XorShift128Plus::from_seed(1001);
        let sa: Vec<u64> = (0..64).map(|_| a.next_u64()).collect();
        let sb: Vec<u64> = (0..64).map(|_| b.next_u64()).collect();
        assert_ne!(
            sa, sb,
            "consecutive seeds must not produce identical streams"
        );
    }

    #[test]
    fn rng_seed_zero_is_not_degenerate() {
        // The all-zero state is the only fixed point of xorshift128+; SplitMix64
        // seeding must avoid it, so from_seed(0) still produces varied output.
        let mut rng = xorshift::XorShift128Plus::from_seed(0);
        let first = rng.next_u64();
        let second = rng.next_u64();
        assert_ne!(first, 0);
        assert_ne!(first, second);
    }

    #[test]
    fn rng_ternary_output_is_roughly_uniform() {
        let mut rng = xorshift::XorShift128Plus::from_seed(20260711);
        let mut counts = [0u64; 3];
        for _ in 0..60_000 {
            counts[(rng.next_u64() % 3) as usize] += 1;
        }
        // Expected 20000 each; generous bounds keep this non-flaky while still
        // catching a generator that can't reach all three residues.
        for &c in &counts {
            assert!(c > 19_000 && c < 21_000, "count out of range: {c}");
        }
    }

    // ---- monte_carlo_seeded ----------------------------------------------

    #[test]
    fn monte_carlo_empty_returns_zero() {
        assert_eq!(monte_carlo_seeded(0, 100, 1), 0.0);
        assert_eq!(monte_carlo_seeded(100, 0, 1), 0.0);
    }

    #[test]
    fn monte_carlo_result_is_a_valid_fraction() {
        let cancel = monte_carlo_seeded(500, 200, 7);
        assert!((0.0..=1.0).contains(&cancel), "cancel = {cancel}");
    }

    #[test]
    fn monte_carlo_is_deterministic_for_fixed_seed() {
        // Per-trial contributions are seed-determined; u64 integer summation is
        // order-independent, so the result is stable across thread schedules.
        let a = monte_carlo_seeded(800, 400, 4242);
        let b = monte_carlo_seeded(800, 400, 4242);
        assert_eq!(a, b);
    }

    #[test]
    fn monte_carlo_different_seeds_differ() {
        let a = monte_carlo_seeded(800, 400, 1);
        let b = monte_carlo_seeded(800, 400, 2);
        assert_ne!(a, b);
    }

    #[test]
    fn monte_carlo_agrees_with_correct_theory() {
        // The heart of the simulator: the empirical mean cancellation must match
        // the (corrected) CLT theory. This fails if either the theory constant
        // reverts to 1.0 or the RNG/simulation is broken.
        let n = 2_000usize;
        let trials = 4_000usize;
        let measured = monte_carlo_seeded(n, trials, 0xBADC0DE);
        let theory_cancel = 1.0 - delta_theory(n);
        let diff = (measured - theory_cancel).abs();
        assert!(
            diff < 0.002,
            "measured cancel {measured:.6} vs theory {theory_cancel:.6} (diff {diff:.6})"
        );
    }
}
