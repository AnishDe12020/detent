//! M4.4: opt-in process-wide allocation verification for workloads.rs.
//! Compile only with the `allocation-check` Cargo feature.
//! This is NOT a timing benchmark. All constructors, fixture generation and
//! reporting occur outside the monitored regions. No parallel test runner.

use super::{
    BASE, MIXED_CAP, MIXED_TICKS, build_fixture, execute, new_book, opposite, test_support::Rng,
};
use detent::{
    book::{OrderError, Trade},
    types::{OrderId, Price, Qty, Side},
};
use std::{
    alloc::{self, GlobalAlloc, Layout, System},
    hint::black_box,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

struct CountingAllocator;
static ALLOC: AtomicU64 = AtomicU64::new(0);
static ZEROED: AtomicU64 = AtomicU64::new(0);
static REALLOC: AtomicU64 = AtomicU64::new(0);
static DEALLOC: AtomicU64 = AtomicU64::new(0);

// SAFETY: preserve System's pointer/layout/ownership contracts unchanged.
// The counters do not allocate, acquire locks, print, or panic.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC.fetch_add(1, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ZEROED.fetch_add(1, Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        REALLOC.fetch_add(1, Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        DEALLOC.fetch_add(1, Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    alloc: u64,
    zeroed: u64,
    realloc: u64,
    dealloc: u64,
}

impl Counts {
    fn now() -> Self {
        Self {
            alloc: ALLOC.load(Relaxed),
            zeroed: ZEROED.load(Relaxed),
            realloc: REALLOC.load(Relaxed),
            dealloc: DEALLOC.load(Relaxed),
        }
    }

    fn since(self, before: Self) -> Self {
        Self {
            alloc: self.alloc.wrapping_sub(before.alloc),
            zeroed: self.zeroed.wrapping_sub(before.zeroed),
            realloc: self.realloc.wrapping_sub(before.realloc),
            dealloc: self.dealloc.wrapping_sub(before.dealloc),
        }
    }
}

// Verify that each counter is actually reached through the global allocator.
// This is a diagnostic positive control, not a soundness assumption.
fn positive_control() {
    let small = Layout::from_size_align(64, 8).unwrap();
    let large = Layout::from_size_align(128, 8).unwrap();
    let before = Counts::now();
    // SAFETY: both layouts have nonzero size, matching alignment, and every
    // pointer is checked before access. Free with its current allocation layout.
    unsafe {
        let ptr = alloc::alloc(black_box(small));
        if ptr.is_null() {
            alloc::handle_alloc_error(small);
        }
        ptr.write(42);
        let ptr = alloc::realloc(black_box(ptr), small, black_box(large.size()));
        if ptr.is_null() {
            alloc::handle_alloc_error(large);
        }
        assert_eq!(black_box(ptr).read(), 42);
        alloc::dealloc(black_box(ptr), large);

        let ptr = alloc::alloc_zeroed(black_box(small));
        if ptr.is_null() {
            alloc::handle_alloc_error(small);
        }
        assert_eq!(black_box(ptr).read(), 0);
        alloc::dealloc(black_box(ptr), small);
    }
    let d = Counts::now().since(before);
    println!("positive control: {d:?}");
    assert!(
        d.alloc >= 1 && d.zeroed >= 1 && d.realloc >= 1 && d.dealloc >= 2,
        "allocator positive control failed: {d:?}"
    );
}

// Snapshot monotonically increasing counters instead of enabling/disabling
// instrumentation. This executable intentionally does not start Criterion or
// worker threads. Any allocation on another thread would also be counted.
fn check(label: &str, commands: usize, body: impl FnOnce()) -> bool {
    let before = Counts::now();
    body();
    let d = Counts::now().since(before);
    let pass = d == Counts::default();
    println!(
        "{label}: commands={commands} alloc={} alloc_zeroed={} realloc={} dealloc={} {}",
        d.alloc,
        d.zeroed,
        d.realloc,
        d.dealloc,
        if pass { "PASS" } else { "FAIL" },
    );
    pass
}

fn verify_mixed(bursty: bool, rounds: usize) -> bool {
    // Use the exact fixtures and independent oracle from the benchmark.
    let f = build_fixture(bursty);
    let mut book = new_book(MIXED_CAP, MIXED_TICKS);
    let mut trades = Vec::with_capacity(f.max_fills.max(256));
    let capacity = trades.capacity();
    let label = if bursty {
        "mixed/bursty"
    } else {
        "mixed/steady"
    };
    let commands = rounds * (f.seed.len() + f.events.len() + f.remaining.len());

    // Start with a newly constructed book: no insert/cancel warmup to hide
    // first-use allocation. Reuse the SAME book through every replay cycle.
    check(label, commands, || {
        for _ in 0..rounds {
            for &event in &f.seed {
                execute(&mut book, &mut trades, event);
                assert!(trades.is_empty());
            }
            for (&event, expected) in f.events.iter().zip(&f.expected) {
                execute(&mut book, &mut trades, event);
                assert_eq!(trades.as_slice(), expected.trades.as_slice());
                assert_eq!((book.best_bid(), book.best_ask()), expected.bbo);
            }
            for &id in &f.remaining {
                assert!(book.cancel_order(id));
            }
            assert_eq!((book.best_bid(), book.best_ask()), (None, None));
            assert_eq!(trades.capacity(), capacity);
        }
        black_box(&book);
    })
}

fn verify_churn(cycles: usize) -> bool {
    // Maintain a full slab, cancel a random live ID, then insert a new ID.
    // Exercises high index occupancy with a changing key population.
    let cap = MIXED_CAP;
    let mut book = new_book(cap, MIXED_TICKS);
    let mut trades = Vec::with_capacity(1);
    let mut live: Vec<OrderId> = (0..cap as OrderId).collect();
    let mut rng = Rng(0x2718281828459045);
    let end_id = (cap as OrderId).checked_add(cycles as OrderId).unwrap();
    check("full-capacity churn", 2 * cap + 2 * cycles, || {
        for &id in &live {
            let price = BASE + rng.pick(MIXED_TICKS as u64);
            book.add_limit_order(id, Side::Ask, price, 1, &mut trades)
                .unwrap();
        }
        for id in cap as OrderId..end_id {
            let i = rng.pick(cap as u64) as usize;
            assert!(book.cancel_order(live[i]));
            let price = BASE + rng.pick(MIXED_TICKS as u64);
            book.add_limit_order(id, Side::Ask, price, 1, &mut trades)
                .unwrap();
            live[i] = id;
        }
        for &id in &live {
            assert!(book.cancel_order(id));
        }
        assert!(trades.is_empty());
        assert_eq!((book.best_bid(), book.best_ask()), (None, None));
        black_box(&book);
    })
}

fn verify_full_sweep(maker_side: Side) -> bool {
    let cap = MIXED_CAP;
    let ticks = MIXED_TICKS;
    assert_eq!(cap % ticks, 0);
    let taker_side = opposite(maker_side);
    let price_at = |depth: usize| -> Price {
        if maker_side == Side::Ask {
            BASE + depth as Price
        } else {
            BASE + (ticks - 1 - depth) as Price
        }
    };
    let best_price = price_at(0);
    let limit = price_at(ticks - 1);
    let best_qty = (cap / ticks * 2) as Qty;
    let fresh_id = cap as OrderId;
    let sweep_id = fresh_id + 1;
    let mut book = new_book(cap, ticks);
    let mut trades = Vec::with_capacity(cap);
    let capacity = trades.capacity();
    let mut no_space: Vec<Trade> = Vec::new();
    let label = if maker_side == Side::Ask {
        "full ask sweep + rejections"
    } else {
        "full bid sweep + rejections"
    };

    // cap adds + seven rejected adds + partial fill + large sweep + cancel.
    check(label, cap + 10, || {
        // Every price level contains four FIFO makers of quantity two.
        // A passive add must succeed even with zero trade-buffer capacity.
        for i in 0..cap {
            book.add_limit_order(
                i as OrderId,
                maker_side,
                price_at(i % ticks),
                2,
                &mut no_space,
            )
            .unwrap();
        }
        let quote = (book.best_bid(), book.best_ask());
        assert_eq!(super::best(&book, maker_side), Some((best_price, best_qty)));
        assert!(no_space.is_empty());

        let rejected = [
            (0, taker_side, limit, 1, OrderError::DuplicateId),
            (fresh_id, taker_side, BASE - 1, 1, OrderError::InvalidPrice),
            (
                fresh_id,
                taker_side,
                BASE + ticks as Price,
                1,
                OrderError::InvalidPrice,
            ),
            (fresh_id, taker_side, limit, 0, OrderError::InvalidQuantity),
            (
                fresh_id,
                maker_side,
                best_price,
                Qty::MAX,
                OrderError::QuantityOverflow,
            ),
            (
                fresh_id,
                maker_side,
                best_price,
                1,
                OrderError::CapacityExceeded,
            ),
            (
                fresh_id,
                taker_side,
                limit,
                1,
                OrderError::TradeBufferTooSmall,
            ),
        ];
        for (id, side, price, qty, error) in rejected {
            assert_eq!(
                book.add_limit_order(id, side, price, qty, &mut no_space),
                Err(error)
            );
            assert_eq!((book.best_bid(), book.best_ask()), quote);
            assert!(no_space.is_empty());
            assert_eq!(no_space.capacity(), 0);
        }

        // Crossing while full, with no freed maker slot yet.
        book.add_limit_order(fresh_id, taker_side, best_price, 1, &mut trades)
            .unwrap();
        assert_eq!(
            trades.as_slice(),
            &[Trade {
                maker_id: 0,
                taker_id: fresh_id,
                price: best_price,
                qty: 1,
            }]
        );
        assert_eq!(
            super::best(&book, maker_side),
            Some((best_price, best_qty - 1))
        );
        trades.clear();

        // Consume every maker in price/FIFO order. Total remaining maker qty
        // is 2*cap-1, so one unit of the taker rests using a recycled slot.
        book.add_limit_order(sweep_id, taker_side, limit, 2 * cap as Qty, &mut trades)
            .unwrap();
        assert_eq!(trades.len(), cap);
        for (j, i) in (0..ticks)
            .flat_map(|depth| (depth..cap).step_by(ticks))
            .enumerate()
        {
            assert_eq!(
                trades[j],
                Trade {
                    maker_id: i as OrderId,
                    taker_id: sweep_id,
                    price: price_at(i % ticks),
                    qty: if i == 0 { 1 } else { 2 },
                }
            );
        }
        assert_eq!(super::best(&book, maker_side), None);
        assert_eq!(super::best(&book, taker_side), Some((limit, 1)));
        assert!(book.cancel_order(sweep_id));
        assert_eq!((book.best_bid(), book.best_ask()), (None, None));
        assert_eq!(trades.capacity(), capacity);
        black_box(&book);
    })
}

fn verify_sparse(side: Side) -> bool {
    const TICKS: usize = 65_536;
    const CYCLES: usize = 4096;
    let probe = if side == Side::Ask {
        BASE
    } else {
        BASE + TICKS as Price - 1
    };
    let anchor = if side == Side::Ask {
        BASE + TICKS as Price - 1
    } else {
        BASE
    };
    let mut book = new_book(4, TICKS);
    let mut trades = Vec::with_capacity(1);
    let label = if side == Side::Ask {
        "sparse ask churn"
    } else {
        "sparse bid churn"
    };
    check(label, 2 + CYCLES * 2, || {
        book.add_limit_order(0, side, anchor, 10, &mut trades)
            .unwrap();
        for i in 0..CYCLES {
            trades.clear();
            book.add_limit_order(1, side, probe, 1, &mut trades)
                .unwrap();
            assert_eq!(super::best(&book, side), Some((probe, 1)));
            if i % 2 == 0 {
                assert!(book.cancel_order(1));
                assert!(trades.is_empty());
            } else {
                book.add_limit_order(2, opposite(side), probe, 1, &mut trades)
                    .unwrap();
                assert_eq!(
                    trades.as_slice(),
                    &[Trade {
                        maker_id: 1,
                        taker_id: 2,
                        price: probe,
                        qty: 1,
                    }]
                );
            }
            assert_eq!(super::best(&book, side), Some((anchor, 10)));
        }
        assert!(book.cancel_order(0));
        assert_eq!((book.best_bid(), book.best_ask()), (None, None));
        black_box(&book);
    })
}

fn verify_all_orders(bursty: bool, rounds: usize) -> bool {
    use super::test_support::all_orders as m5;

    let f = m5::build_fixture(bursty);
    let (mut book, mut trades) = m5::new_state();

    let capacity = trades.capacity();
    let commands = rounds * m5::commands_per_round(&f);

    let label = if bursty {
        "all_orders/bursty"
    } else {
        "all_orders/steady"
    };

    check(label, commands, || {
        for _ in 0..rounds {
            m5::seed(&f, &mut book, &mut trades);

            m5::replay::<true>(&f, &mut book, &mut trades);

            m5::drain(&f, &mut book, &mut trades);

            assert_eq!(trades.capacity(), capacity);
        }
    })
}

pub(super) fn run() {
    const ROUNDS: usize = 128;
    const CHURN: usize = 1_000_000;
    println!("detent allocation verification (not a latency benchmark)");
    positive_control();
    let mut passed = true;
    // Non-short-circuiting: collect all counter results even if one phase fails.
    passed &= verify_full_sweep(Side::Ask);
    passed &= verify_full_sweep(Side::Bid);
    passed &= verify_sparse(Side::Ask);
    passed &= verify_sparse(Side::Bid);
    passed &= verify_mixed(false, ROUNDS);
    passed &= verify_mixed(true, ROUNDS);
    passed &= verify_churn(CHURN);
    passed &= verify_all_orders(false, ROUNDS);
    passed &= verify_all_orders(true, ROUNDS);
    assert!(passed, "one or more monitored regions called the allocator");
    println!("PASS: zero Rust global allocator calls across all monitored regions");
}
