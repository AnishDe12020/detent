# Benchmarks

Full numbers behind the [README](README.md#performance), plus how to rerun them. Everything here was recorded at a specific commit, so if you've changed the code, measure again instead of comparing against these.

M1–M7 are the milestones listed in the [README](README.md#milestones). The headline numbers come from:

- M6 kernel latency: [`7371a46`](https://github.com/AnishDe12020/detent/commit/7371a46)
- M7 pipeline and queue: [`7edd6e5`](https://github.com/AnishDe12020/detent/commit/7edd6e5)

## Measurement environment

| | |
| :--- | :--- |
| CPU | AMD Ryzen 7 9700X, 8 cores / 16 logical CPUs |
| Cache | 48 KiB L1d and 1 MiB L2 per core, 32 MiB shared L3 |
| OS | Ubuntu 24.04, bare metal (OVH) |
| Compiler | rustc 1.100.0 (`0ef1bc386`), LLVM 23.1.5 |
| Build | Default Cargo `bench` profile; no special flags recorded |
| Crates | Criterion 0.8.2, proptest 1.12.0, hdrhistogram 7.6.0, loom 0.7.3 |

It's a bare-metal server, not a tuned benchmark rig. The governor defaults to `powersave`, no cores are isolated (no `isolcpus` or `nohz_full`), and I didn't log load per run. These were never meant as best-case numbers, so expect noise. Pinning stops migration but not interrupts.

The SPSC and pipeline benches hard-code CPU numbers. Here 2 and 10 are SMT siblings and 2, 4, 6 are separate cores. Check `lscpu -e` and adjust if yours differ.

If you post new results, save this with them:

```sh
git rev-parse HEAD
git status --short
rustc -Vv
uname -a
lscpu -e=CPU,CORE,SOCKET,NODE,CACHE
cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor | sort -u
```

## Correctness

```sh
cargo test --release --lib

# loom
cargo test --release --features loom --lib spsc::loom_tests

# miri, 8 seeds, needs nightly
rustup component add miri --toolchain nightly
MIRIFLAGS="-Zmiri-many-seeds=0..8" cargo +nightly miri test --lib spsc
```

CI only runs the first one plus `cargo clippy`. I run Loom, Miri and the allocation check below by hand.

### Allocation check

```sh
cargo bench --bench workloads --features allocation-check
```

Swaps in a counting global allocator and replays the workloads. Fails if any monitored region allocates. A positive control first checks all four counters fire.

Last run: 14 December 2026, at `4f0061d`.

| Region | Commands | Allocator calls |
| :--- | ---: | ---: |
| Full ask sweep + rejections | 16,394 | 0 |
| Full bid sweep + rejections | 16,394 | 0 |
| Sparse ask churn | 8,194 | 0 |
| Sparse bid churn | 8,194 | 0 |
| `mixed/steady` | 5,435,264 | 0 |
| `mixed/bursty` | 4,849,664 | 0 |
| Full-capacity churn | 2,032,768 | 0 |
| `all_orders/steady` | 4,926,336 | 0 |
| `all_orders/bursty` | 4,849,536 | 0 |
| **Total** | **22,142,744** | **0** |

Setup, teardown and the threaded pipeline are outside the regions. So matching doesn't allocate on these workloads, not that nothing ever does. Never used for timing.

## Workloads

The [all-order fixtures](test_support/all_orders.rs) are made-up but deterministic command streams. Each seeds a book (16,384 order slots, 4,096-tick price window) and replays 32,768 commands using every command type, rejections included. Bursty leans into aggressive orders every so often, so it trades more.

| | Steady | Bursty |
| :--- | ---: | ---: |
| Commands | 32,768 | 32,768 |
| Limit / market / IOC | 9,870 / 1,609 / 1,590 | 10,676 / 2,144 / 1,827 |
| FOK / post-only | 1,587 / 6,528 | 1,716 / 5,944 |
| Modify / cancel | 4,369 / 7,215 | 4,150 / 6,311 |
| Trades | 15,326 | 18,083 |
| FOK rejections | 171 | 198 |
| Post-only rejections | 676 | 606 |
| Fingerprint | `94cb13381b1cfc08` | `62601cd67c9fb2e8` |

The fingerprint is an FNV-1a hash over every seed and replay command. If yours doesn't match, you're not running the same workload and the numbers below won't line up.

```sh
taskset -c 2 cargo bench --bench workloads -- all_orders
```

The same suite also has `mixed` (limit and cancel only) and `sparse_bbo`, which knocks out the best price by cancel or by fill when the next level is anywhere from 1 to 65,535 ticks away. Don't compare their rates with `all_orders`; they're measuring different things.

```sh
taskset -c 2 cargo bench --bench workloads -- mixed
taskset -c 2 cargo bench --bench workloads -- sparse_bbo

# per-command latency on mixed
DETENT_MIXED_TAIL=1 taskset -c 2 cargo bench --bench workloads
```

## Matching-kernel latency (M6)

Recorded at `7371a46`, before the pipeline existed. Each command is timed with `RDTSCP` + `LFENCE` on CPU 2, and cycles are turned into nanoseconds with a calibrated TSC frequency. If the thread ever ends up on a different CPU between the two reads, the run bails out. Each workload pools 1,048,576 samples from 32 replays.

| Workload | p50 | p99 | p99.9 |
| :--- | ---: | ---: | ---: |
| Steady | 40.08 ns | 90.17 ns | 120.23 ns |
| Bursty | 40.08 ns | 90.17 ns | 130.25 ns |

Two things to keep in mind:

- Two back-to-back timer reads take 20.04 ns (median), and that's included. I don't subtract it, since instrumentation overhead isn't guaranteed to be additive or constant.
- On this CPU `RDTSCP` advances in 38-tick steps (~10.02 ns at the ~3.79 GHz TSC), so samples sit on a 10 ns grid: 40.08 ns is four steps and the 20.04 ns overhead is two. Differences under a step aren't resolvable. That's consistent with both workloads showing the same p50 and p99, but doesn't prove they're equal.

```sh
# Linux x86-64 only
DETENT_TSC_TAIL=1 taskset -c 2 cargo bench --bench workloads
```

### Hardware counters

Replays a workload 4,096 times (~158M commands) with `perf` counters on only around the replay, via a control FIFO:

```sh
cargo bench --bench workloads --no-run   # prints the binary path
mkdir -p /tmp/detent-perf
mkfifo /tmp/detent-perf/ctl /tmp/detent-perf/ack
DETENT_PERF_DIR=/tmp/detent-perf DETENT_PROFILE=steady \
    perf stat --delay=-1 --control fifo:/tmp/detent-perf/ctl,/tmp/detent-perf/ack \
    -e cycles:u,instructions:u,branch-misses:u \
    taskset -c 2 <path to workloads executable>
```

Swap in `DETENT_PROFILE=bursty` for the other fixture. I didn't keep the counter output from M6, so there are no numbers here.

## SPSC pipeline (M7)

### Throughput

Direct runs on CPU 4. The pipeline puts producer, matcher and consumer on CPUs 2, 4 and 6 with two 1,024-slot queues. Timing runs from producer release to last completion. A verification run beforehand, whose timing is thrown away, checks every trade and outcome against the model.

| Workload | Direct (M commands/s) | Pipeline (M commands/s) | Retained |
| :--- | ---: | ---: | ---: |
| Steady | 33.20 | 16.02 | 48.3% |
| Bursty | 42.88 | 21.00 | 49.0% |

Median of five runs per path, alternating which one went first.

```sh
DETENT_PIPELINE=1 cargo bench --bench workloads
```

### Completion latency

One command in flight at a time. The submitter (CPU 2) sends a command and waits for all its trades and its completion from the matcher (CPU 4) before sending the next. It's timed with `Instant`, so the number includes both queue hops, the matching and the timer.

| Workload | p50 | p99 | p99.9 | Worst sample |
| :--- | ---: | ---: | ---: | ---: |
| Steady | 161 ns | 240 ns | 351 ns | 9,889 ns |
| Bursty | 180 ns | 281 ns | 371 ns | 8,435 ns |

Percentiles are the median of three runs. The worst sample is across all three (98,304 commands per workload).

```sh
DETENT_PIPELINE=1 DETENT_PIPELINE_LATENCY=1 cargo bench --bench workloads
```

This is the pipeline as a whole. It doesn't tell you how much is the queue, and it says nothing about latency under a steady offered load. M6 and M7 also use different timers, so subtracting one table from the other doesn't give you the queue cost.

## Queue microbenchmarks

Each throughput run pushes five million `u64`s after a 100,000-message warmup. The bench does five rounds over every capacity, in three placements (same thread, SMT siblings 2+10, separate cores 2+4), rotating the order each round.

### Padding and cursor caching (ABBA)

I ran three versions of the queue in A-B-B-A order, so if the machine drifts during the run it hits both sides about equally:

| Revision | Commit |
| :--- | :--- |
| Unpadded | `abb6648` |
| Padded (cursors on separate cache lines) | `f5cd58e` |
| Padded + cached remote cursor | `2c8b714` |

Each cell is the average of the two five-run medians for that version, in millions of messages per second. I recomputed all of them from the raw logs. The two experiments have different padded baselines, so compare within a column, not across.

Separate cores (CPUs 2 and 4):

| Capacity | Unpadded → padded | Change | Padded → cached | Change |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 9.46 → 14.10 | +49% | 13.94 → 13.61 | −2% |
| 64 | 182.81 → 193.64 | +6% | 188.39 → 272.19 | +44% |
| 1,024 | 220.34 → 273.41 | +24% | 184.25 → 411.35 | +123% |
| 65,536 | 222.66 → 319.09 | +43% | 256.44 → 499.33 | +95% |

SMT siblings (CPUs 2 and 10):

| Capacity | Unpadded → padded | Change | Padded → cached | Change |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 22.51 → 22.98 | +2% | 22.41 → 22.83 | +2% |
| 64 | 160.69 → 159.00 | −1% | 178.33 → 337.89 | +89% |
| 1,024 | 160.96 → 167.24 | +4% | 178.83 → 358.52 | +100% |
| 65,536 | 159.43 → 185.10 | +16% | 173.76 → 844.24 | +386% |

Padding helps a lot across cores and much less on SMT siblings (only +16% at 65,536). That makes sense, since siblings share an L1 and there's no line bouncing between cores. Caching the remote cursor helps in both cases once the queue has some room. At capacity 1 every push and pop has to see the other side's update anyway, so caching can't help.

The 65,536 numbers jump around a lot between runs. I wouldn't treat that 844 M/s SMT result as typical.

```sh
cargo bench --bench spsc
```

To redo the ABBA comparison, put each version in its own worktree, build them all first so compile time doesn't get mixed in, then run them in order:

```sh
git worktree add --detach ../detent-unpadded abb6648
git worktree add --detach ../detent-padded f5cd58e
git worktree add --detach ../detent-cached 2c8b714

for v in unpadded padded cached; do
    cargo bench --manifest-path "../detent-$v/Cargo.toml" --bench spsc --no-run
done

# padding: A B B A
for v in unpadded padded padded unpadded; do
    cargo bench --manifest-path "../detent-$v/Cargo.toml" --bench spsc
done

# caching: A B B A
for v in padded cached cached padded; do
    cargo bench --manifest-path "../detent-$v/Cargo.toml" --bench spsc
done
```

### Round trip

One message bouncing over two capacity-one queues: CPU 2 sends, the peer sends it back, and CPU 2 times the round trip. A million samples per run, three runs per placement, and I report the median of the three runs' percentiles.

| Placement | p50 | p99 | p99.9 |
| :--- | ---: | ---: | ---: |
| SMT siblings (2, 10) | 60 ns | 81 ns | 91 ns |
| Separate cores (2, 4) | 141 ns | 190 ns | 270 ns |

```sh
cargo bench --bench spsc -- --latency
```

## Older results (M1–M2)

These are from early on and are mostly here for context. The code they measured has been replaced, but the M1 and M2 commits are still in history and the depth benchmark still lives in [`benches/latency.rs`](benches/latency.rs).

### Tree vs. flat price levels

M1 kept price levels in a `BTreeMap`. M2 swapped that for a flat tick-indexed array and an occupancy bitmap and changed nothing else. The benchmark keeps 65,536 orders resting, spread over more and more occupied prices, and runs batches of 4,096 adds and 4,096 cancels. Nothing trades and no level ever empties, so it measures passive adds and cancels at existing levels (index and slab work included), not finding a new best price. It isn't an isolated lookup benchmark.

| Occupied prices | M1 ns/call | M2 ns/call | Speedup |
| ---: | ---: | ---: | ---: |
| 1 | 10.58 | 11.07 | 0.96× |
| 64 | 14.49 | 10.70 | 1.35× |
| 1,024 | 15.90 | 9.04 | 1.76× |
| 4,096 | 44.36 | 10.20 | 4.35× |

ns/call is Criterion's batch estimate divided by the 8,192 calls. With one price the tree is tiny and actually a bit faster. At 4,096 prices M1 falls off a cliff and M2 barely moves. I only ran each engine once (M2 first), so this isn't ABBA-controlled.

On the original mixed add/cancel bench, M2 took 21% less time than M1 (273.35 µs vs. 346.68 µs per batch).

Commits: M1 [`59053e9`](https://github.com/AnishDe12020/detent/commit/59053e9), M2 [`b9c9756`](https://github.com/AnishDe12020/detent/commit/b9c9756), depth benchmark [`f20438e`](https://github.com/AnishDe12020/detent/commit/f20438e).

### Mixed-trace latency through M3

Per-command latency on the limit/cancel `mixed` traces, timed with `Instant` (so timer overhead is in there). Each value is the median of ten runs' percentiles.

| Engine | Steady p50 / p99 / p99.9 | Bursty p50 / p99 / p99.9 |
| :--- | ---: | ---: |
| M1 | 60 / 160 / 251 ns | 60 / 190.5 / 300.5 ns |
| M2 | 40 / 110 / 170 ns | 40 / 151 / 230 ns |
| M3 | 30 / 100.5 / 150.5 ns | 40 / 130 / 195.5 ns |

I haven't rerun this since M3.
