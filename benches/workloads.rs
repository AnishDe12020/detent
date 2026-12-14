//! Synthetic workload suite for detent M1-M5.
//! M1: change the constructor in new_book() to OrderBook::new(cap).
use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group};
use detent::{
    book::{OrderBook, OrderError, Trade},
    engine,
    types::{OrderId, Price, Qty, Side},
};
use std::{fmt::Debug, hint::black_box, time::Duration};

// only the pipeline harness uses spsc, so gate it the same way
#[cfg(all(target_os = "linux", not(feature = "allocation-check")))]
use detent::spsc;

#[cfg(feature = "allocation-check")]
#[path = "support/allocation_check.rs"]
mod allocation_check;

#[path = "../test_support/mod.rs"]
mod test_support;

use test_support::{
    BASE, CAP as MIXED_CAP, EVENTS, TICKS as MIXED_TICKS, all_orders,
    mixed::{Event, Fixture, build_fixture},
    opposite,
};

// Allows the same harness to use the old infallible API or M3's Result.
trait Accepted {
    fn accepted(self);
}
impl Accepted for () {
    #[inline(always)]
    fn accepted(self) {}
}
impl<E: Debug> Accepted for Result<(), E> {
    #[inline(always)]
    fn accepted(self) {
        self.unwrap();
    }
}

#[inline]
fn new_book(cap: usize, ticks: usize) -> OrderBook {
    OrderBook::new(cap, BASE, ticks)
}

#[inline]
fn best(book: &OrderBook, side: Side) -> Option<(Price, Qty)> {
    match side {
        Side::Bid => book.best_bid(),
        Side::Ask => book.best_ask(),
    }
}

// -------- Sparse BBO churn --------
// All cases have the same price window and at most TWO resting orders.
// Only the tick distance and the depletion mechanism vary.
fn bench_sparse_bbo(c: &mut Criterion) {
    const TICKS: usize = 65_536;
    const BATCH: usize = 1024;
    let mut group = c.benchmark_group("sparse_bbo");
    group
        .sample_size(30)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));
    // Two mutations per pair. Also includes a BBO read after each pair.
    group.throughput(Throughput::Elements((BATCH * 2) as u64));

    for side in [Side::Ask, Side::Bid] {
        for via_fill in [false, true] {
            let name = format!(
                "{}_{}",
                if side == Side::Ask { "ask" } else { "bid" },
                if via_fill { "fill" } else { "cancel" }
            );
            for gap in [1u64, 64, 4096, 65_535] {
                group.bench_with_input(BenchmarkId::new(&name, gap), &gap, |b, &gap| {
                    let probe = if side == Side::Ask {
                        BASE
                    } else {
                        BASE + TICKS as u64 - 1
                    };
                    let anchor = if side == Side::Ask {
                        probe + gap
                    } else {
                        probe - gap
                    };
                    let mut book = new_book(4096, TICKS);
                    let mut trades = Vec::with_capacity(1);
                    book.add_limit_order(1, side, anchor, 10, &mut trades)
                        .accepted();

                    // Validate one complete cycle before timing.
                    book.add_limit_order(2, side, probe, 1, &mut trades)
                        .accepted();
                    assert_eq!(best(&book, side), Some((probe, 1)));
                    if via_fill {
                        book.add_limit_order(3, opposite(side), probe, 1, &mut trades)
                            .accepted();
                        assert_eq!(
                            trades.as_slice(),
                            &[Trade {
                                maker_id: 2,
                                taker_id: 3,
                                price: probe,
                                qty: 1,
                            }]
                        );
                    } else {
                        assert!(book.cancel_order(2));
                        assert!(trades.is_empty());
                    }
                    assert_eq!(best(&book, side), Some((anchor, 10)));
                    trades.clear();

                    b.iter(|| {
                        for i in 0..BATCH as u64 {
                            let maker = 10 + 2 * i;
                            trades.clear();
                            book.add_limit_order(maker, side, probe, 1, &mut trades)
                                .accepted();
                            if via_fill {
                                book.add_limit_order(
                                    maker + 1,
                                    opposite(side),
                                    probe,
                                    1,
                                    &mut trades,
                                )
                                .accepted();
                                black_box(trades.as_slice());
                            } else {
                                assert!(book.cancel_order(maker));
                            }
                            black_box(best(&book, side));
                        }
                        black_box(&book);
                    });
                    assert_eq!(best(&book, side), Some((anchor, 10)));
                    assert_eq!(best(&book, opposite(side)), None);
                });
            }
        }
    }
    group.finish();
}

// -------- Mixed event stream --------
#[inline]
fn execute(book: &mut OrderBook, trades: &mut Vec<Trade>, event: Event) {
    trades.clear();
    match event {
        Event::Add {
            id,
            side,
            price,
            qty,
        } => book
            .add_limit_order(id, side, price, qty, trades)
            .accepted(),
        Event::Cancel { id } => assert!(book.cancel_order(id)),
    }
}

fn setup(f: &Fixture) -> (OrderBook, Vec<Trade>) {
    let mut book = new_book(MIXED_CAP, MIXED_TICKS);
    let mut trades = Vec::with_capacity(f.max_fills.max(256));
    // Identical warm-up across versions: touch the slab and grow the old
    // dynamic ID map outside the measured replay. Does not prove zero faults.
    for i in 0..MIXED_CAP as u64 {
        book.add_limit_order(
            (1u64 << 63) + i,
            Side::Ask,
            BASE + MIXED_TICKS as u64 - 1,
            1,
            &mut trades,
        )
        .accepted();
    }
    for i in 0..MIXED_CAP as u64 {
        assert!(book.cancel_order((1u64 << 63) + i));
    }
    for &event in &f.seed {
        execute(&mut book, &mut trades, event);
    }
    assert!(trades.is_empty());
    (book, trades)
}

fn validate(f: &Fixture) {
    let (mut book, mut trades) = setup(f);
    for (i, (&event, expected)) in f.events.iter().zip(&f.expected).enumerate() {
        execute(&mut book, &mut trades, event);
        assert_eq!(
            trades.as_slice(),
            expected.trades.as_slice(),
            "trade mismatch at event {i}: {event:?}"
        );
        assert_eq!(
            (book.best_bid(), book.best_ask()),
            expected.bbo,
            "BBO mismatch at event {i}: {event:?}"
        );
    }
    // Verify all expected resting IDs are cancellable; no ghost orders remain.
    for &id in &f.remaining {
        assert!(book.cancel_order(id));
    }
    assert_eq!((book.best_bid(), book.best_ask()), (None, None));
}

fn bench_mixed(c: &mut Criterion) {
    let mut group = c.benchmark_group("mixed");
    group
        .sample_size(30)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));
    group.throughput(Throughput::Elements(EVENTS as u64));
    for bursty in [false, true] {
        let label = if bursty { "bursty" } else { "steady" };
        let f = build_fixture(bursty);
        validate(&f); // Full untimed per-event trade/BBO validation.
        group.bench_function(label, |b| {
            b.iter_batched_ref(
                || setup(&f),
                |(book, trades)| {
                    for &event in &f.events {
                        execute(book, trades, event);
                        black_box(trades.as_slice());
                    }
                    black_box(&*book);
                },
                BatchSize::PerIteration,
            );
        });
    }
    group.finish();
}

fn bench_all_orders(c: &mut Criterion) {
    use all_orders as m5;

    let mut group = c.benchmark_group("all_orders");

    group
        .sample_size(30)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));

    group.throughput(Throughput::Elements(EVENTS as u64));

    for bursty in [false, true] {
        let label = if bursty { "bursty" } else { "steady" };

        let f = m5::build_fixture(bursty);

        // Verify every outcome, trade and BBO before timing.
        {
            let (mut book, mut trades) = m5::new_state();
            m5::seed(&f, &mut book, &mut trades);
            m5::replay::<true>(&f, &mut book, &mut trades);
            m5::drain(&f, &mut book, &mut trades);
        }

        group.bench_function(label, |b| {
            b.iter_batched_ref(
                || {
                    let (mut book, mut trades) = m5::new_state();

                    m5::warm(&mut book, &mut trades);
                    m5::seed(&f, &mut book, &mut trades);

                    (book, trades)
                },
                |(book, trades)| {
                    m5::replay::<false>(&f, book, trades);
                },
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_sparse_bbo, bench_mixed, bench_all_orders);
// Opt-in individual-event timing for the very same mixed trace.
// Unlike Criterion throughput, this includes per-event timer overhead.
#[cfg(not(feature = "allocation-check"))]
fn mixed_tail() {
    use hdrhistogram::Histogram;
    use std::time::Instant;
    for bursty in [false, true] {
        let label = if bursty { "bursty" } else { "steady" };
        let f = build_fixture(bursty);
        validate(&f);
        for run in 1..=10 {
            let (mut book, mut trades) = setup(&f);
            let mut hist: [Histogram<u64>; 4] = std::array::from_fn(|_| Histogram::new(3).unwrap());
            let mut max = [0u64; 4];
            for (&event, expected) in f.events.iter().zip(&f.expected) {
                let start = Instant::now();
                execute(&mut book, &mut trades, event);
                black_box(trades.as_slice());
                let ns = start.elapsed().as_nanos() as u64;
                // Categorize and record outside the measured interval.
                let class = match event {
                    Event::Cancel { .. } => 3,
                    Event::Add { .. } if expected.trades.is_empty() => 1,
                    Event::Add { .. } => 2,
                };
                for j in [0, class] {
                    hist[j].record(ns).unwrap();
                    max[j] = max[j].max(ns);
                }
            }
            for (j, category) in ["all", "nonmatching_add", "matching_add", "cancel"]
                .into_iter()
                .enumerate()
            {
                let h = &hist[j];
                println!(
                    "{label} run={run} {category} n={} p50={}ns p99={}ns p99.9={}ns max={}ns",
                    h.len(),
                    h.value_at_quantile(0.5),
                    h.value_at_quantile(0.99),
                    h.value_at_quantile(0.999),
                    max[j]
                );
            }
            black_box(&book);
        }
    }
}

#[cfg(feature = "allocation-check")]
fn main() {
    allocation_check::run();
}

#[cfg(not(feature = "allocation-check"))]
fn main() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if std::env::var_os("DETENT_TSC_TAIL").is_some() {
            all_orders::measure::tsc_tail();
            return;
        }

        if let Ok(mode) = std::env::var("DETENT_PROFILE") {
            assert!(mode == "steady" || mode == "bursty");

            all_orders::measure::profile(mode == "bursty");
            return;
        }
    }

    #[cfg(target_os = "linux")]
    if std::env::var_os("DETENT_PIPELINE").is_some() {
        all_orders::pipeline::run();
        return;
    }

    if std::env::var_os("DETENT_MIXED_TAIL").is_some() {
        mixed_tail();
    } else {
        benches();
        Criterion::default().configure_from_args().final_summary();
    }
}
