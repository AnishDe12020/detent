# Detent

[![CI](https://github.com/AnishDe12020/detent/actions/workflows/ci.yml/badge.svg)](https://github.com/AnishDe12020/detent/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE.md)

A bounded, allocation-free limit order book and matching engine in Rust, with an optional lock-free SPSC pipeline.

I built Detent to learn how data layout, allocation and cross-core communication show up in latency, and to practise measuring them properly. It has one writer and fixed capacity, and everything is allocated up front. Each major milestone was benchmarked against the previous one, and the engine is checked against an independent reference model.

### Highlights

- **40 ns measured median per command**, including about 20 ns of timer overhead, and 33–43 M commands/s single-threaded on synthetic all-order workloads.
- **Zero heap allocations** on the matching path across 22.1 M monitored commands, verified with a counting global allocator and a positive control.
- **Differential testing** of every order type (limit, market, IOC, FOK, post-only, modify, cancel) against a simple model that shares none of the engine's data structures.
- **Lock-free SPSC queue** checked with Loom and Miri. Miri caught a real data race in an earlier version. Caching remote cursors gave 2.2× throughput at capacity 1,024, with a 141 ns cross-core round trip.
- **A measured negative result.** Moving matching onto its own core halved throughput. The [analysis](#through-the-pipeline-m7) explains why I think that is.

| Workload | Direct dispatch | Three-thread pipeline | Two-thread round trip, p50 / p99 |
| --- | ---: | ---: | ---: |
| Steady | 33.20 M commands/s | 16.02 M commands/s | 161 / 240 ns |
| Bursty | 42.88 M commands/s | 21.00 M commands/s | 180 / 281 ns |

Measured on a Ryzen 7 9700X (Ubuntu 24.04) at [M7](#milestones) ([`7edd6e5`](https://github.com/AnishDe12020/detent/commit/7edd6e5)). It's a bare-metal server, but the benchmark cores weren't isolated and the governor was left at its default, so treat the absolute numbers as indicative. Methodology is in [Performance](#performance), and full results and reproduction steps are in [BENCHMARKS.md](BENCHMARKS.md).

## Getting started

Not published on crates.io. Add it from git (requires Rust 1.88+):

```toml
[dependencies]
detent = { git = "https://github.com/AnishDe12020/detent" }
```

### Build, test and bench

```sh
cargo build --release
cargo test --release --lib

# loom
cargo test --release --features loom --lib spsc::loom_tests

cargo bench --bench workloads   # all-order, mixed and sparse-BBO throughput
cargo bench --bench latency     # add/cancel and deep-book batches
cargo bench --bench spsc        # queue throughput, Linux only, pins CPUs
```

Miri, the allocation check and the other bench modes are in [BENCHMARKS.md](BENCHMARKS.md).

### Direct mode

```rust
use detent::{
    book::{OrderBook, OrderError},
    engine::{dispatch, Command, Outcome},
    types::Side,
};

// 1024 orders, ticks 10_000..=14_095
let mut book = OrderBook::new(1024, 10_000, 4096);

// never grown by the book, size it up front
let mut trades = Vec::with_capacity(1024);

// two asks
dispatch(&mut book, &mut trades, Command::Limit(1, Side::Ask, 10_100, 5));
dispatch(&mut book, &mut trades, Command::Limit(2, Side::Ask, 10_105, 5));

// buy 7: all of #1, 2 from #2
let outcome = dispatch(&mut book, &mut trades, Command::Market(3, Side::Bid, 7));
assert_eq!(outcome, Outcome::Remainder(0));
assert_eq!((trades[0].maker_id, trades[0].price, trades[0].qty), (1, 10_100, 5));
assert_eq!((trades[1].maker_id, trades[1].price, trades[1].qty), (2, 10_105, 2));
assert_eq!(book.best_ask(), Some((10_105, 3)));
trades.clear(); // dispatch appends

// rejected, book untouched
let outcome = dispatch(&mut book, &mut trades, Command::PostOnly(4, Side::Bid, 10_105, 1));
assert_eq!(outcome, Outcome::Rejected(OrderError::WouldCross));

assert_eq!(dispatch(&mut book, &mut trades, Command::Cancel(2)), Outcome::Cancelled(true));
assert_eq!(book.best_ask(), None);
```

### SPSC mode

`engine::run` drives a book (borrowed mutably) on whatever thread calls it, usually a dedicated matcher thread that owns the book. Send `Request`s in, get `Event`s out. A command's trades always arrive before its `Completed`.

```rust
use detent::{
    book::OrderBook,
    engine::{run, Command, Event, Request},
    spsc::channel,
    types::Side,
};
use std::{hint::spin_loop, thread};

let (mut requests, ingress) = channel::<Request>(1024);
let (egress, mut events) = channel::<Event>(1024);

let matcher = thread::spawn(move || {
    let mut book = OrderBook::new(1024, 10_000, 4096);
    let mut trades = Vec::with_capacity(1024);
    run(&mut book, &mut trades, ingress, egress);
});

for mut req in [
    Request::Execute(Command::Limit(1, Side::Ask, 10_100, 5)),
    Request::Execute(Command::Market(2, Side::Bid, 3)),
    Request::Shutdown,
] {
    // full ring hands it back, retry
    while let Err(back) = requests.try_push(req) {
        req = back;
    }
}

loop {
    match events.try_pop() {
        Some(Event::Trade(t)) => println!("trade {} @ {}", t.qty, t.price),
        Some(Event::Completed(outcome)) => println!("{outcome:?}"),
        Some(Event::Stopped) => break,
        None => spin_loop(),
    }
}
matcher.join().unwrap();
```

This example only works because three requests fit in the rings. With a real workload, drain `events` concurrently, on another thread or interleaved with sending. Otherwise both rings fill up and producer and matcher spin forever. The matcher also can't tell if the other end died, so keep draining until `Stopped`.

## Design

Detent runs in one of two modes, and both use the same book and the same `dispatch()`:

```mermaid
flowchart LR
    subgraph direct["Direct mode · no SPSC · caller's thread"]
        CALLER["caller"] -->|"dispatch()"| B1[("OrderBook")]
    end

    subgraph spsc["SPSC mode · benchmark's three-core configuration"]
        PROD["producer<br/>CPU 2"] -->|Request| RQ[["request ring<br/>1,024 slots"]]
        RQ --> MATCH["matcher<br/>engine::run · CPU 4"]
        MATCH -->|"dispatch()"| B2[("OrderBook")]
        MATCH -->|"Trade … Completed"| EQ[["event ring<br/>1,024 slots"]]
        EQ --> CONS["consumer<br/>CPU 6"]
    end
```

Direct mode is the default and the faster one. In SPSC mode every request and every trade crosses a core through a ring, which roughly [halves throughput](#through-the-pipeline-m7) on these workloads.

Inside the book, everything is preallocated and there's a single writer:

```mermaid
flowchart LR
    IDX["ID index<br/>OrderId → slab slot<br/>linear probing, ≤ 50% load"]
    SLAB["Order slab<br/>32-byte orders + free list<br/>prev / next = FIFO links"]
    LVL["Price levels, one array per side<br/>indexed by tick: head, tail, total qty"]
    BMP["Occupancy bitmap<br/>tick → summary → root"]
    IDX -->|"cancel / modify"| SLAB
    LVL -->|"head / tail"| SLAB
    SLAB -->|price_idx| LVL
    LVL -->|"level empties"| BMP
    BMP -->|"next best price"| LVL
```

An order ID resolves through the index to a slab slot, slots chain into per-price FIFOs, and when a level empties the bitmap finds the next best price without scanning the array.

| Piece | How it works | Trade-off |
| --- | --- | --- |
| Price levels | Flat array per side indexed by tick, cached best price, three-level occupancy bitmap. | Lookup is an array index and the bitmap skips empty gaps. Costs memory for every tick in the window. |
| Order storage | Fixed slab with an intrusive free list. Each price is a doubly linked FIFO. | `Order` is asserted to be 32 bytes. |
| Order-ID lookup | Power-of-two hash table, SplitMix64, linear probing, backward-shift delete. | Max 50% load, no resizing, no tombstones. Probe length still depends on the workload. |
| Matching | Price-time priority, fills at the maker's price. | Serial, needs `&mut` on the book. |
| Trade output | Caller's `Vec<Trade>`, checked for room before matching and never grown. | Reserves for the worst case, so some orders get rejected even if their fills would fit. |

Code: [`book.rs`](src/book.rs), [`side.rs`](src/side.rs), [`slab.rs`](src/slab.rs), [`index.rs`](src/index.rs) and [`types.rs`](src/types.rs).

### Order types

- Limit matches at its price or better and rests the remainder.
- Market and IOC fill what they can and return the rest without resting. IOC has a price limit.
- FOK checks liquidity first and is rejected unless it fills completely.
- Post-only is rejected if it would cross.
- Modify keeps queue priority if you only shrink quantity at the same price. A new price or bigger quantity re-enters as a fresh order, matching first if it crosses, and loses priority. No change is a no-op.
- Cancel removes by ID and says whether it existed.

Prices are integer ticks. Bad input comes back as an `OrderError` (bad price/qty, duplicate ID, unknown ID on modify, book full, overflow, FOK can't fill, post-only would cross, trade buffer too small).

### SPSC queue

A fixed power-of-two ring, one producer, one consumer, no locks. Head and tail sit on separate cache lines, and each side caches the other's cursor so it only rereads it when the ring looks full or empty. That caching mattered a lot ([numbers](#spsc-queue-microbenchmarks)). Acquire/release hands slots back and forth. `try_push` gives the value back when full, `try_pop` returns `None` when empty.

See [`spsc.rs`](src/spsc.rs) and [`engine.rs`](src/engine.rs).

## Correctness

- Invariant checks cover FIFO links, bitmaps, level quantities, index/slab consistency and an uncrossed book.
- Property tests run random command streams against the book and an independent vector-based model. Outcomes, trades, book state and rejections must match.
- A counting allocator saw zero alloc/realloc/dealloc calls over 22,142,744 commands in nine regions, including seeding, draining and rejections. Setup and teardown are outside those regions, and a positive control checks the counters work.
- The queue has tests for FIFO order, wraparound, non-`Copy` payloads and drops, two Loom tests, and clean Miri runs over eight seeds. A capacity-one pipeline test covers multi-trade commands, backpressure and shutdown.

Miri caught a real data race in an earlier version. I had some load orderings wrong.

Tests: [`src/book/tests.rs`](src/book/tests.rs), [`test_support/model.rs`](test_support/model.rs), [`test_support/fuzz.rs`](test_support/fuzz.rs), [`allocation_check.rs`](benches/support/allocation_check.rs), [`src/spsc/tests.rs`](src/spsc/tests.rs), [`loom_tests.rs`](src/spsc/loom_tests.rs) and [`src/engine/tests.rs`](src/engine/tests.rs).. CI runs unit tests and Clippy; Loom, Miri and the allocation check I run by hand ([commands](BENCHMARKS.md#correctness)).

## Performance

Everything ran on the same bare-metal Ryzen 7 9700X without isolated cores, so expect some run-to-run noise. Setup and commands are in [BENCHMARKS.md](BENCHMARKS.md#measurement-environment).

### Workloads

Two deterministic fixtures, steady and bursty. Each seeds a book (16,384 slots, 4,096 ticks) and replays 32,768 commands of every type. Bursty has spikes of aggressive flow, so it trades more.

| Fixture | Fingerprint | Trades | Rejected FOK / post-only |
| --- | --- | ---: | ---: |
| Steady | `94cb13381b1cfc08` | 15,326 | 171 / 676 |
| Bursty | `62601cd67c9fb2e8` | 18,083 | 198 / 606 |

### Matching kernel (M6)

Each command timed with `RDTSCP`/`LFENCE` on a pinned core, ~1M samples per workload.

| Workload | p50 | p99 | p99.9 |
| --- | ---: | ---: | ---: |
| Steady | 40.08 ns | 90.17 ns | 120.23 ns |
| Bursty | 40.08 ns | 90.17 ns | 130.25 ns |

These include the timer: two back-to-back reads alone take 20.04 ns at the median. I don't subtract that, because instrumentation cost isn't guaranteed to be additive or constant. On this CPU, `RDTSCP` advances in 38-tick steps (about 10 ns), so every sample lands on a 10 ns grid. 40.08 ns is four steps, and differences smaller than a step can't be resolved. That's consistent with both workloads reporting the same p50 and p99, though it doesn't prove they're equal.

### Through the pipeline (M7)

Moving the book to its own core didn't help. Matching is still serial and throughput roughly halved.

| Workload | Direct (M commands/s) | Pipeline (M commands/s) | Retained |
| --- | ---: | ---: | ---: |
| Steady | 33.20 | 16.02 | 48.3% |
| Bursty | 42.88 | 21.00 | 49.0% |

Same fixtures, two 1,024-slot queues, median of five alternating runs. This times the whole pipeline, so it doesn't isolate the queue.

On steady, direct is ~30 ns a command and the pipeline ~62 ns, while a bare `u64` crosses the same 1,024-slot queue in ~2.4 ns (all amortized from throughput). That suggests raw queue overhead isn't the whole story, but the `u64` benchmark uses a smaller payload at saturation, so it can't pin down what moving real requests and events costs. My hypothesis is that the extra time goes into moving request and event cache lines between cores, more so when a command produces several trades. On average a command produces 0.47 trades on steady and 0.55 on bursty. I haven't tested this yet; the experiment is described under [open questions](#limits-and-open-questions).

Round trip, one command at a time: CPU 2 submits and waits for the trades and completion from the matcher on CPU 4.

| Workload | p50 | p99 | p99.9 | Worst sample |
| --- | ---: | ---: | ---: | ---: |
| Steady | 161 ns | 240 ns | 351 ns | 9,889 ns |
| Bursty | 180 ns | 281 ns | 371 ns | 8,435 ns |

Median of three runs, worst sample across all (98,304 commands each). Unloaded, closed loop. M6 and M7 use different timers, so don't subtract them.

### SPSC queue microbenchmarks

Three queue versions run ABBA: unpadded, padded, padded + cached cursors. Millions of `u64`/s across two cores (CPUs 2 and 4), 5M messages a run. Each figure is the mean of two five-run medians.

| Capacity | Unpadded → padded | Padded → cached (separate run) |
| ---: | ---: | ---: |
| 1 | 9.46 → 14.10 | 13.94 → 13.61 |
| 64 | 182.81 → 193.64 | 188.39 → 272.19 |
| 1,024 | 220.34 → 273.41 | 184.25 → 411.35 |
| 65,536 | 222.66 → 319.09 | 256.44 → 499.33 |

Caching more than doubled throughput at 1,024 and did nothing at capacity 1, where every op has to see the other side anyway. Compare within a column, the baselines differ. SMT numbers are in [BENCHMARKS.md](BENCHMARKS.md#queue-microbenchmarks).

Ping-pong over two capacity-one queues: 60 / 81 / 91 ns (p50 / p99 / p99.9) on SMT siblings, 141 / 190 / 270 ns across cores.

## Design decisions

Flat price levels turn lookup into an array index. On a passive add/cancel benchmark with 65,536 resting orders across 4,096 prices, the flat version was 4.35× faster than the `BTreeMap` one. One flat bitmap was slow across big empty gaps, so I added summary levels.

The custom ID index stayed for fixed memory and no allocation, not speed. `HashMap` with a fast hasher kept up fine. A SIMD version was slower, so I dropped it.

Relative price offsets took `Order` from 40 to 32 bytes ([`80fc35f`](https://github.com/AnishDe12020/detent/commit/80fc35f)). The throughput change was within noise, but the smaller layout stayed.

A much faster queue still gave a slower pipeline, so direct dispatch is the default. Use the queues only if you need matching on another thread.

## Milestones

I built it in stages and benchmarked each one. M1–M7 elsewhere refer to these.

| | What changed | Commits |
| --- | --- | --- |
| M1 | `BTreeMap` price levels, FIFO matching, first tests and timing | `f84af44` → `59053e9` |
| M2 | Flat tick-indexed levels with one bitmap, tested against M1 to make sure behaviour didn't change | `2833553` → `b9c9756` |
| M3 | Hard capacity limits, all-or-nothing rejections, custom order-ID index, mixed workload | `9cc0355` → `dc14bd3` |
| M4 | Hierarchical bitmaps, slab with an intrusive free list, bounded trade output, allocation checks | `ca827d6` → `e932e34` |
| M5 | Market, IOC, modify, FOK and post-only, checked against a reference model | `704f6ae` → `886f209` |
| M6 | 32-byte orders, hardware-counter profiling, TSC latency timing | `80fc35f`, `7371a46` |
| M7 | SPSC queue (checked with Loom and Miri), CPU topology experiments, the matching pipeline | `81e47c1` → `7edd6e5` |

## Limits and open questions

- In-memory, one instrument, bounded price range. No networking, journaling, recovery, accounts or risk.
- The pipeline spins and assumes both ends stay alive. No timeouts.
- The allocation check covers matching only, not your code or the pipeline. Preallocation doesn't stop page faults or scheduler hiccups.
- Loom and Miri check some interleavings, not all. Not a proof.
- Pinned threads still get interrupted. Synthetic percentiles, not real-time guarantees.
- Some early experiments (like the SIMD index) no longer have a harness.

The open question: how much work must a stage do before moving it to another core pays off? The plan is to add tunable market-data serialization per command, run the same work inline and pipelined, and compare throughput and tail latency at fixed loads. Benchmarking a well-known SPSC queue on the same box would separate the cost of my queue from the cost of the architecture. Both are still open.

## License

Apache License, Version 2.0. See [LICENSE.md](LICENSE.md).
