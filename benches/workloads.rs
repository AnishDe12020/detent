//! Synthetic workload suite for detent M1/M2/M3.
//! M1: change the constructor in new_book() to OrderBook::new(cap).
use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group};
use detent::{
    book::{OrderBook, OrderError, Trade},
    types::{OrderId, Price, Qty, Side},
};
use std::{
    fmt::Debug,
    hint::black_box,
    time::{Duration, Instant},
};

#[cfg(feature = "allocation-check")]
#[path = "support/allocation_check.rs"]
mod allocation_check;

#[path = "../test_support/m5_semantics.rs"]
mod m5_semantics;

const BASE: Price = 10_000;
const MIXED_TICKS: usize = 4096;
const MIXED_CAP: usize = 16_384;
const EVENTS: usize = 32_768;
const SEED_LEVELS: u64 = 256;
const SEED_ORDERS_PER_LEVEL: u64 = 8;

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
fn opposite(side: Side) -> Side {
    match side {
        Side::Bid => Side::Ask,
        Side::Ask => Side::Bid,
    }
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
// Independent, deliberately simple FIFO model used ONLY to generate and
// validate the trace. It does not use detent's matching engine or index.
#[derive(Clone, Copy, Debug)]
enum Event {
    Add {
        id: OrderId,
        side: Side,
        price: Price,
        qty: Qty,
    },
    Cancel {
        id: OrderId,
    },
}
type Quote = Option<(Price, Qty)>;
type Bbo = (Quote, Quote);

#[derive(Clone, Copy)]
struct Resting {
    id: OrderId,
    side: Side,
    price: Price,
    qty: Qty,
}

fn better(side: Side, a: Price, b: Price) -> bool {
    match side {
        Side::Bid => a > b,
        Side::Ask => a < b,
    }
}

#[derive(Default)]
struct Model {
    live: Vec<Resting>,
    full_fills: usize,
    partial_fills: usize,
}
impl Model {
    fn bbo(&self) -> Bbo {
        let mut bid: Quote = None;
        let mut ask: Quote = None;
        for o in &self.live {
            let q = match o.side {
                Side::Bid => &mut bid,
                Side::Ask => &mut ask,
            };
            match *q {
                None => *q = Some((o.price, o.qty)),
                Some((p, _)) if better(o.side, o.price, p) => *q = Some((o.price, o.qty)),
                Some((p, qty)) if p == o.price => *q = Some((p, qty + o.qty)),
                _ => {}
            }
        }
        (bid, ask)
    }

    fn apply(&mut self, event: Event) -> Vec<Trade> {
        let mut trades = Vec::new();
        match event {
            Event::Cancel { id } => {
                let i = self
                    .live
                    .iter()
                    .position(|o| o.id == id)
                    .expect("live cancel ID");
                self.live.remove(i); // Preserve insertion order (FIFO).
            }
            Event::Add {
                id,
                side,
                price,
                mut qty,
            } => {
                while qty != 0 {
                    let mut candidate: Option<usize> = None;
                    for (i, o) in self.live.iter().enumerate() {
                        if o.side == side {
                            continue;
                        }
                        let crosses = match side {
                            Side::Bid => price >= o.price,
                            Side::Ask => price <= o.price,
                        };
                        if !crosses {
                            continue;
                        }
                        // Strict comparison: ties retain the earliest order.
                        if candidate.map_or(true, |j| better(o.side, o.price, self.live[j].price)) {
                            candidate = Some(i);
                        }
                    }
                    let Some(i) = candidate else {
                        break;
                    };
                    let maker = self.live[i];
                    let fill = qty.min(maker.qty);
                    trades.push(Trade {
                        maker_id: maker.id,
                        taker_id: id,
                        price: maker.price,
                        qty: fill,
                    });
                    qty -= fill;
                    if fill == maker.qty {
                        self.live.remove(i);
                        self.full_fills += 1;
                    } else {
                        self.live[i].qty -= fill;
                        self.partial_fills += 1;
                    }
                }
                if qty > 0 {
                    self.live.push(Resting {
                        id,
                        side,
                        price,
                        qty,
                    });
                }
            }
        }
        trades
    }
}

// Fixed PRNG: identical events across processes, engines and builds.
struct Rng(u64);
impl Rng {
    fn pick(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        (x ^ (x >> 31)) % n
    }
}

struct Expected {
    trades: Vec<Trade>,
    bbo: Bbo,
}
struct Fixture {
    seed: Vec<Event>,
    events: Vec<Event>,
    expected: Vec<Expected>,
    remaining: Vec<OrderId>,
    max_fills: usize,
}

// A reproducibility fingerprint, not a cryptographic hash.
fn fingerprint(events: impl IntoIterator<Item = Event>) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for event in events {
        let fields = match event {
            Event::Add {
                id,
                side,
                price,
                qty,
            } => [1, id, (side == Side::Bid) as u64, price, qty],
            Event::Cancel { id } => [2, id, 0, 0, 0],
        };
        for x in fields {
            for byte in x.to_le_bytes() {
                h = (h ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            }
        }
    }
    h
}

fn build_fixture(bursty: bool) -> Fixture {
    const MID: Price = BASE + MIXED_TICKS as u64 / 2;
    const LAST: Price = BASE + MIXED_TICKS as u64 - 1;
    let mut rng = Rng(0xdecafbad12345678);
    let mut model = Model::default();
    let mut seed = Vec::new();
    let mut next_id = 1u64;
    for depth in 1..=SEED_LEVELS {
        for _ in 0..SEED_ORDERS_PER_LEVEL {
            for side in [Side::Bid, Side::Ask] {
                let event = Event::Add {
                    id: next_id,
                    side,
                    price: if side == Side::Bid {
                        MID - depth
                    } else {
                        MID + depth
                    },
                    qty: 1 + rng.pick(64),
                };
                next_id += 1;
                assert!(model.apply(event).is_empty());
                seed.push(event);
            }
        }
    }
    let mut events = Vec::with_capacity(EVENTS);
    let mut expected = Vec::with_capacity(EVENTS);
    let mut quote = model.bbo();
    let mut live_min = model.live.len();
    let mut live_max = live_min;
    let mut max_fills = 1;
    let mut cancels = 0;
    let mut matched_adds = 0;
    let mut fill_count = 0;
    let mut bbo_moves = 0;
    for i in 0..EVENTS {
        let burst = bursty && (i / 512) % 4 == 3;
        let (passive_weight, cancel_weight) = if burst { (35, 20) } else { (55, 30) };
        let roll = rng.pick(100);
        // Keep liquidity in a broad band rather than allowing runaway growth/drain.
        let mode = if model.live.len() <= 1024 {
            0
        } else if model.live.len() >= 8192 {
            1
        } else if roll < passive_weight {
            0
        } else if roll < passive_weight + cancel_weight {
            1
        } else {
            2
        };
        let event = if mode == 1 {
            let idx = rng.pick(model.live.len() as u64) as usize;
            cancels += 1;
            Event::Cancel {
                id: model.live[idx].id,
            }
        } else {
            let (bid, ask) = (quote.0.map(|q| q.0), quote.1.map(|q| q.0));
            let mut side = if rng.pick(2) == 0 {
                Side::Bid
            } else {
                Side::Ask
            };
            if burst && mode == 2 && rng.pick(4) != 0 {
                side = if (i / 2048) % 2 == 0 {
                    Side::Bid
                } else {
                    Side::Ask
                };
            }
            let mut crossing = mode == 2;
            if crossing {
                if (side == Side::Bid && ask.is_none()) || (side == Side::Ask && bid.is_none()) {
                    side = opposite(side);
                }
                if bid.is_none() && ask.is_none() {
                    crossing = false;
                }
            }
            let (price, qty) = if crossing {
                let reach = rng.pick(if burst { 32 } else { 8 });
                let p = match side {
                    Side::Bid => ask.unwrap().saturating_add(reach).min(LAST),
                    Side::Ask => bid.unwrap().saturating_sub(reach).max(BASE),
                };
                (p, 1 + rng.pick(if burst { 256 } else { 96 }))
            } else {
                // If a quote is at the edge of the domain, switch to a side
                // that still has a valid non-crossing price available.
                if (side == Side::Bid && ask == Some(BASE))
                    || (side == Side::Ask && bid == Some(LAST))
                {
                    side = opposite(side);
                }
                let mid = match (bid, ask) {
                    (Some(b), Some(a)) => (b + a) / 2,
                    (Some(b), None) => b.saturating_add(1).min(LAST),
                    (None, Some(a)) => a.saturating_sub(1).max(BASE),
                    (None, None) => MID,
                };
                let offset = match rng.pick(100) {
                    0..=69 => 1 + rng.pick(8),
                    70..=94 => 9 + rng.pick(56),
                    _ => 65 + rng.pick(192),
                };
                let p = match side {
                    Side::Bid => mid
                        .saturating_sub(offset)
                        .max(BASE)
                        .min(ask.map_or(LAST, |a| a - 1)),
                    Side::Ask => mid
                        .saturating_add(offset)
                        .min(LAST)
                        .max(bid.map_or(BASE, |b| b + 1)),
                };
                (p, 1 + rng.pick(64))
            };
            assert!((BASE..=LAST).contains(&price));
            let event = Event::Add {
                id: next_id,
                side,
                price,
                qty,
            };
            next_id += 1;
            event
        };
        let trades = model.apply(event);
        if !trades.is_empty() {
            matched_adds += 1;
        }
        fill_count += trades.len();
        max_fills = max_fills.max(trades.len());
        live_min = live_min.min(model.live.len());
        live_max = live_max.max(model.live.len());
        let new_quote = model.bbo();
        if new_quote.0.map(|q| q.0) != quote.0.map(|q| q.0)
            || new_quote.1.map(|q| q.0) != quote.1.map(|q| q.0)
        {
            bbo_moves += 1;
        }
        quote = new_quote;
        if let (Some((b, _)), Some((a, _))) = quote {
            assert!(b < a);
        }
        events.push(event);
        expected.push(Expected { trades, bbo: quote });
    }
    assert!(live_max <= MIXED_CAP);
    assert!(
        cancels > 0
            && matched_adds > 0
            && model.full_fills > 0
            && model.partial_fills > 0
            && bbo_moves > 0
    );
    let label = if bursty { "bursty" } else { "steady" };
    eprintln!(
        "trace {label}: fingerprint={:016x} events={} nonmatching_adds={} matching_adds={} cancels={} fills={} full={} partial={} bbo_price_changes={} live_min={} live_max={} live_end={} max_fills/event={}",
        fingerprint(seed.iter().chain(events.iter()).copied()),
        events.len(),
        events.len() - cancels - matched_adds,
        matched_adds,
        cancels,
        fill_count,
        model.full_fills,
        model.partial_fills,
        bbo_moves,
        live_min,
        live_max,
        model.live.len(),
        max_fills
    );
    Fixture {
        seed,
        events,
        expected,
        remaining: model.live.iter().map(|o| o.id).collect(),
        max_fills,
    }
}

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
    use m5_semantics as m5;

    let mut group = c.benchmark_group("all_orders");

    group
        .sample_size(30)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));

    group.throughput(Throughput::Elements(m5::EVENTS as u64));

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
fn mixed_tail() {
    use hdrhistogram::Histogram;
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
    if std::env::var_os("DETENT_MIXED_TAIL").is_some() {
        mixed_tail();
    } else {
        benches();
        Criterion::default().configure_from_args().final_summary();
    }
}
