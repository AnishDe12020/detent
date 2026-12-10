//! Shared, independent M5 correctness oracle and deterministic workload.
//! Place at test_support/m5_semantics.rs (relative to the crate root).
//! Include from book.rs (tests only) and benches/workloads.rs.
//! No dependency on the engine's slab, index, bitmaps or matching helpers.
#![allow(dead_code)] // Each harness uses a different subset of the helpers.

use super::{OrderBook, OrderError, OrderId, Price, Qty, Side, Trade};
use std::hint::black_box;

#[derive(Clone, Copy, Debug)]
pub(super) enum Command {
    Limit(OrderId, Side, Price, Qty),
    Market(OrderId, Side, Qty),
    Ioc(OrderId, Side, Price, Qty),
    Fok(OrderId, Side, Price, Qty),
    PostOnly(OrderId, Side, Price, Qty),
    Modify(OrderId, Price, Qty),
    Cancel(OrderId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Applied,
    Remainder(Qty),
    Cancelled(bool),
    Rejected(OrderError),
}

impl Command {
    fn fields(self) -> [u64; 5] {
        let (kind, id, side, price, qty) = match self {
            Self::Limit(id, s, p, q) => (0, id, s, p, q),
            Self::Market(id, s, q) => (1, id, s, 0, q),
            Self::Ioc(id, s, p, q) => (2, id, s, p, q),
            Self::Fok(id, s, p, q) => (3, id, s, p, q),
            Self::PostOnly(id, s, p, q) => (4, id, s, p, q),
            Self::Modify(id, p, q) => (5, id, Side::Bid, p, q),
            Self::Cancel(id) => (6, id, Side::Bid, 0, 0),
        };
        [kind, id, u64::from(side == Side::Bid), price, qty]
    }
}

fn applied(r: Result<(), OrderError>) -> Outcome {
    match r {
        Ok(()) => Outcome::Applied,
        Err(e) => Outcome::Rejected(e),
    }
}
fn remainder(r: Result<Qty, OrderError>) -> Outcome {
    match r {
        Ok(q) => Outcome::Remainder(q),
        Err(e) => Outcome::Rejected(e),
    }
}

// Does NOT clear the output: append semantics are part of the contract.
#[inline]
fn dispatch(book: &mut OrderBook, trades: &mut Vec<Trade>, cmd: Command) -> Outcome {
    match cmd {
        Command::Limit(id, s, p, q) => applied(book.add_limit_order(id, s, p, q, trades)),
        Command::Market(id, s, q) => remainder(book.add_market_order(id, s, q, trades)),
        Command::Ioc(id, s, p, q) => remainder(book.add_ioc_order(id, s, p, q, trades)),
        Command::Fok(id, s, p, q) => applied(book.add_fok_order(id, s, p, q, trades)),
        Command::PostOnly(id, s, p, q) => applied(book.add_post_only_order(id, s, p, q)),
        Command::Modify(id, p, q) => applied(book.modify_order(id, p, q, trades)),
        Command::Cancel(id) => Outcome::Cancelled(book.cancel_order(id)),
    }
}

#[derive(Clone, Copy, Debug)]
struct Resting {
    id: OrderId,
    side: Side,
    price: Price,
    qty: Qty,
}
type Quote = Option<(Price, Qty)>;
type Bbo = (Quote, Quote);

fn eligible(side: Side, limit: Price, maker: Resting) -> bool {
    maker.side != side
        && match side {
            Side::Bid => maker.price <= limit,
            Side::Ask => maker.price >= limit,
        }
}

pub(super) struct Model {
    live: Vec<Resting>, // insertion order, including after cancel/re-entry
    cap: usize,
    base: Price,
    last: Price,
}

impl Model {
    fn new(cap: usize, base: Price, ticks: usize) -> Self {
        Self {
            live: Vec::new(),
            cap,
            base,
            last: base + (ticks as u64 - 1),
        }
    }
    fn position(&self, id: OrderId) -> Option<usize> {
        self.live.iter().position(|o| o.id == id)
    }
    fn quote(&self, side: Side) -> Quote {
        let price = match side {
            Side::Bid => self
                .live
                .iter()
                .filter(|o| o.side == side)
                .map(|o| o.price)
                .max(),
            Side::Ask => self
                .live
                .iter()
                .filter(|o| o.side == side)
                .map(|o| o.price)
                .min(),
        }?;
        Some((
            price,
            u64::try_from(self.level_qty(side, price, None)).unwrap(),
        ))
    }
    fn bbo(&self) -> Bbo {
        (self.quote(Side::Bid), self.quote(Side::Ask))
    }
    fn level_qty(&self, side: Side, price: Price, exclude: Option<OrderId>) -> u128 {
        self.live
            .iter()
            .filter(|o| o.side == side && o.price == price && Some(o.id) != exclude)
            .map(|o| u128::from(o.qty))
            .sum()
    }
    fn crosses(&self, side: Side, price: Price) -> bool {
        self.live.iter().any(|&o| eligible(side, price, o))
    }
    pub(super) fn snapshot(&self) -> Vec<(Side, Price, OrderId, Qty)> {
        let mut rows: Vec<_> = self
            .live
            .iter()
            .map(|o| (o.side, o.price, o.id, o.qty))
            .collect();
        // Stable sort: preserve FIFO among equal-price orders.
        rows.sort_by_key(|o| (u8::from(o.0 == Side::Ask), o.1));
        rows
    }
    fn match_now(
        &mut self,
        id: OrderId,
        side: Side,
        price: Price,
        mut qty: Qty,
        trades: &mut Vec<Trade>,
    ) -> Qty {
        while qty != 0 {
            // Linear scan of live orders; no shared order-book data structures.
            let mut candidate: Option<usize> = None;
            for (i, &o) in self.live.iter().enumerate() {
                if !eligible(side, price, o) {
                    continue;
                }
                let better = candidate.map_or(true, |j| match side {
                    Side::Bid => o.price < self.live[j].price,
                    Side::Ask => o.price > self.live[j].price,
                });
                if better {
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
            } else {
                self.live[i].qty -= fill;
            }
        }
        qty
    }
    fn apply(&mut self, cmd: Command, available: usize, trades: &mut Vec<Trade>) -> Outcome {
        use Command::*;
        use OrderError::*;
        if let Cancel(id) = cmd {
            return Outcome::Cancelled(self.position(id).map(|i| self.live.remove(i)).is_some());
        }
        if let Modify(id, price, qty) = cmd {
            if qty == 0 {
                return Outcome::Rejected(InvalidQuantity);
            }
            let Some(i) = self.position(id) else {
                return Outcome::Rejected(UnknownOrder);
            };
            let old = self.live[i];
            if !(self.base..=self.last).contains(&price) {
                return Outcome::Rejected(InvalidPrice);
            }
            if price == old.price && qty <= old.qty {
                self.live[i].qty = qty;
                return Outcome::Applied;
            }
            if self.level_qty(old.side, price, Some(id)) + u128::from(qty) > u128::from(Qty::MAX) {
                return Outcome::Rejected(QuantityOverflow);
            }
            if self.crosses(old.side, price)
                && u128::from(qty).min((self.live.len() - 1) as u128) > available as u128
            {
                return Outcome::Rejected(TradeBufferTooSmall);
            }
            self.live.remove(i);
            let qty = self.match_now(id, old.side, price, qty, trades);
            if qty != 0 {
                self.live.push(Resting {
                    id,
                    side: old.side,
                    price,
                    qty,
                });
            }
            return Outcome::Applied;
        }
        let (id, side, price, qty) = match cmd {
            Limit(id, s, p, q) | Ioc(id, s, p, q) | Fok(id, s, p, q) | PostOnly(id, s, p, q) => {
                (id, s, p, q)
            }
            Market(id, s, q) => (
                id,
                s,
                if s == Side::Bid {
                    Price::MAX
                } else {
                    Price::MIN
                },
                q,
            ),
            _ => unreachable!(),
        };
        if qty == 0 {
            return Outcome::Rejected(InvalidQuantity);
        }
        if !matches!(cmd, Market(..)) && !(self.base..=self.last).contains(&price) {
            return Outcome::Rejected(InvalidPrice);
        }
        if self.position(id).is_some() {
            return Outcome::Rejected(DuplicateId);
        }
        let crosses = self.crosses(side, price);
        let lacks_output = u128::from(qty).min(self.live.len() as u128) > available as u128;
        match cmd {
            PostOnly(..) => {
                if crosses {
                    return Outcome::Rejected(WouldCross);
                }
                if self.level_qty(side, price, None) + u128::from(qty) > u128::from(Qty::MAX) {
                    return Outcome::Rejected(QuantityOverflow);
                }
                if self.live.len() == self.cap {
                    return Outcome::Rejected(CapacityExceeded);
                }
                self.live.push(Resting {
                    id,
                    side,
                    price,
                    qty,
                });
                Outcome::Applied
            }
            Limit(..) => {
                if self.level_qty(side, price, None) + u128::from(qty) > u128::from(Qty::MAX) {
                    return Outcome::Rejected(QuantityOverflow);
                }
                if !crosses && self.live.len() == self.cap {
                    return Outcome::Rejected(CapacityExceeded);
                }
                if crosses && lacks_output {
                    return Outcome::Rejected(TradeBufferTooSmall);
                }
                let qty = self.match_now(id, side, price, qty, trades);
                if qty != 0 {
                    self.live.push(Resting {
                        id,
                        side,
                        price,
                        qty,
                    });
                }
                Outcome::Applied
            }
            Fok(..) => {
                // Independent liquidity check: sum eligible individual makers in u128.
                let liquidity: u128 = self
                    .live
                    .iter()
                    .filter(|&&o| eligible(side, price, o))
                    .map(|o| u128::from(o.qty))
                    .sum();
                if liquidity < u128::from(qty) {
                    return Outcome::Rejected(InsufficientLiquidity);
                }
                if lacks_output {
                    return Outcome::Rejected(TradeBufferTooSmall);
                }
                assert_eq!(self.match_now(id, side, price, qty, trades), 0);
                Outcome::Applied
            }
            Ioc(..) | Market(..) => {
                if crosses && lacks_output {
                    return Outcome::Rejected(TradeBufferTooSmall);
                }
                Outcome::Remainder(self.match_now(id, side, price, qty, trades))
            }
            _ => unreachable!(),
        }
    }
}

struct Rng(u64);
impl Rng {
    fn pick(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        (x ^ (x >> 31)) % n
    }
    fn side(&mut self) -> Side {
        if self.pick(2) == 0 {
            Side::Bid
        } else {
            Side::Ask
        }
    }
}

// Tight-capacity, boundary-biased random operations. Include live and dead
// IDs, re-used IDs, all u64 sentinel values, invalid quantities and prices.
fn random_command(model: &Model, rng: &mut Rng, ticks: usize) -> Command {
    let live = if model.live.is_empty() {
        None
    } else {
        Some(model.live[rng.pick(model.live.len() as u64) as usize])
    };
    let id = match rng.pick(8) {
        0 => OrderId::MAX,
        1 => 0,
        2..=4 => live.map_or(rng.pick(32), |o| o.id),
        _ => rng.pick(32),
    };
    let price = match rng.pick(10) {
        0 => model
            .base
            .checked_sub(1)
            .or_else(|| model.last.checked_add(1))
            .unwrap_or(model.base),
        1 => model
            .last
            .checked_add(1)
            .or_else(|| model.base.checked_sub(1))
            .unwrap_or(model.last),
        2 => model.base,
        3 => model.last,
        4 => model.base + (63u64).min(ticks as u64 - 1),
        5 => model.base + (64u64).min(ticks as u64 - 1),
        6 => live.map_or(model.base, |o| o.price),
        _ => model.base + rng.pick(ticks as u64),
    };
    let qty = match rng.pick(8) {
        0 => 0,
        1 => Qty::MAX,
        2 => Qty::MAX - 1,
        3 => 1,
        _ => 1 + rng.pick(16),
    };
    let side = rng.side();
    match rng.pick(7) {
        0 => Command::Limit(id, side, price, qty),
        1 => Command::Market(id, side, qty),
        2 => Command::Ioc(id, side, price, qty),
        3 => Command::Fok(id, side, price, qty),
        4 => Command::PostOnly(id, side, price, qty),
        5 => {
            if let Some(o) = live {
                match rng.pick(5) {
                    0 => return Command::Modify(o.id, o.price, o.qty),
                    1 => return Command::Modify(o.id, o.price, (o.qty / 2).max(1)),
                    2 => return Command::Modify(o.id, o.price, o.qty.saturating_add(1)),
                    _ => {}
                }
            }
            Command::Modify(id, price, qty)
        }
        _ => Command::Cancel(id),
    }
}

pub(super) fn verify_random(
    seed: u64,
    cap: usize,
    base: Price,
    ticks: usize,
    output_slots: usize,
    mut verify_state: impl FnMut(&OrderBook, &Model),
) {
    let mut rng = Rng(seed);
    let mut book = OrderBook::new(cap, base, ticks);
    let mut model = Model::new(cap, base, ticks);
    let mut trades = Vec::with_capacity(output_slots);
    let mut expected = Vec::new();
    let capacity = trades.capacity();
    for step in 0..256 {
        trades.clear();
        expected.clear();
        // Sometimes retain old output, so remaining capacity rather than
        // total capacity is tested, including a completely full output Vec.
        if rng.pick(4) == 0 {
            let prefix = rng.pick(capacity as u64 + 1) as usize;
            for _ in 0..prefix {
                let old_trade = Trade {
                    maker_id: 0,
                    taker_id: OrderId::MAX,
                    price: base,
                    qty: 1,
                };
                trades.push(old_trade);
                expected.push(old_trade);
            }
        }
        let cmd = random_command(&model, &mut rng, ticks);
        let wanted = model.apply(cmd, capacity - trades.len(), &mut expected);
        let got = dispatch(&mut book, &mut trades, cmd);
        assert_eq!(got, wanted, "seed={seed} step={step} {cmd:?}");
        assert_eq!(trades, expected, "seed={seed} step={step} {cmd:?}");
        assert_eq!(
            (book.best_bid(), book.best_ask()),
            model.bbo(),
            "seed={seed} step={step} {cmd:?}"
        );
        assert_eq!(trades.capacity(), capacity);
        verify_state(&book, &model);
    }
}

// New benchmark fixture. Keep the original M1-compatible mixed traces intact.
const CAP: usize = 16_384;
const BASE: Price = 10_000;
const TICKS: usize = 4096;
pub(super) const EVENTS: usize = 32_768;
const LAST: Price = BASE + TICKS as u64 - 1;
const MID: Price = BASE + TICKS as u64 / 2;

struct Expected {
    outcome: Outcome,
    trades: Vec<Trade>,
    bbo: Bbo,
}
pub(super) struct Fixture {
    seed: Vec<Command>,
    events: Vec<Command>,
    expected: Vec<Expected>,
    remaining: Vec<OrderId>,
}

fn opposite(s: Side) -> Side {
    if s == Side::Bid { Side::Ask } else { Side::Bid }
}
fn passive(model: &Model, mut side: Side, rng: &mut Rng) -> (Side, Price) {
    let (bid, ask) = model.bbo();
    if (side == Side::Bid && ask.map(|q| q.0) == Some(BASE))
        || (side == Side::Ask && bid.map(|q| q.0) == Some(LAST))
    {
        side = opposite(side);
    }
    let p = match side {
        Side::Bid => bid
            .map_or(MID, |q| q.0)
            .saturating_sub(rng.pick(32))
            .max(BASE)
            .min(ask.map_or(LAST, |q| q.0 - 1)),
        Side::Ask => ask
            .map_or(MID, |q| q.0)
            .saturating_add(rng.pick(32))
            .min(LAST)
            .max(bid.map_or(BASE, |q| q.0 + 1)),
    };
    (side, p)
}
fn aggressive(model: &Model, side: Side, rng: &mut Rng) -> Price {
    let reach = rng.pick(16);
    match side {
        Side::Bid => model
            .quote(Side::Ask)
            .map_or(LAST, |q| q.0.saturating_add(reach).min(LAST)),
        Side::Ask => model
            .quote(Side::Bid)
            .map_or(BASE, |q| q.0.saturating_sub(reach).max(BASE)),
    }
}

pub(super) fn build_fixture(bursty: bool) -> Fixture {
    let mut rng = Rng(0xa9e765f10293847b);
    let mut model = Model::new(CAP, BASE, TICKS);
    let mut seed = Vec::new();
    let mut id = 1;
    for depth in 1..=256 {
        for _ in 0..8 {
            for side in [Side::Bid, Side::Ask] {
                let cmd = Command::Limit(
                    id,
                    side,
                    if side == Side::Bid {
                        MID - depth
                    } else {
                        MID + depth
                    },
                    1 + rng.pick(64),
                );
                id += 1;
                assert_eq!(model.apply(cmd, CAP, &mut Vec::new()), Outcome::Applied);
                seed.push(cmd);
            }
        }
    }
    let mut events = Vec::with_capacity(EVENTS);
    let mut expected = Vec::with_capacity(EVENTS);
    let mut counts = [0usize; 7];
    let mut rejects = [0usize; 7];
    let mut fills = 0;
    let mut live_min = model.live.len();
    let mut live_max = live_min;
    for i in 0..EVENTS {
        let burst = bursty && (i / 512) % 4 == 3;
        let roll = rng.pick(100);
        let kind = if model.live.len() <= 1024 {
            0
        } else if model.live.len() >= 8192 {
            6
        } else if burst {
            match roll {
                0..=19 => 0,
                20..=34 => 4,
                35..=49 => 6,
                50..=64 => 5,
                65..=79 => 1,
                80..=89 => 2,
                _ => 3,
            }
        } else {
            match roll {
                0..=29 => 0,
                30..=49 => 4,
                50..=71 => 6,
                72..=84 => 5,
                85..=89 => 1,
                90..=94 => 2,
                _ => 3,
            }
        };
        let side = rng.side();
        let q = 1 + rng.pick(if burst { 256 } else { 64 });
        let cmd = match kind {
            0 => {
                if model.live.len() > 1024 && rng.pick(5) == 0 {
                    Command::Limit(id, side, aggressive(&model, side, &mut rng), q)
                } else {
                    let (s, p) = passive(&model, side, &mut rng);
                    Command::Limit(id, s, p, q)
                }
            }
            1 => Command::Market(id, side, q),
            2 => Command::Ioc(id, side, aggressive(&model, side, &mut rng), q),
            3 => Command::Fok(
                id,
                side,
                aggressive(&model, side, &mut rng),
                if rng.pick(8) == 0 { 100_000 } else { q },
            ),
            4 => {
                if rng.pick(10) == 0 {
                    Command::PostOnly(id, side, aggressive(&model, side, &mut rng), q)
                } else {
                    let (s, p) = passive(&model, side, &mut rng);
                    Command::PostOnly(id, s, p, q)
                }
            }
            5 => {
                let o = model.live[rng.pick(model.live.len() as u64) as usize];
                match rng.pick(4) {
                    0 => Command::Modify(o.id, o.price, (o.qty / 2).max(1)),
                    1 => Command::Modify(o.id, o.price, o.qty + 1),
                    2 => Command::Modify(o.id, o.price, o.qty),
                    _ => Command::Modify(o.id, aggressive(&model, o.side, &mut rng), q),
                }
            }
            _ => Command::Cancel(model.live[rng.pick(model.live.len() as u64) as usize].id),
        };
        id += 1;
        let mut trades = Vec::new();
        let outcome = model.apply(cmd, CAP, &mut trades);
        counts[kind] += 1;
        if matches!(outcome, Outcome::Rejected(_)) {
            rejects[kind] += 1;
        }
        fills += trades.len();
        live_min = live_min.min(model.live.len());
        live_max = live_max.max(model.live.len());
        events.push(cmd);
        expected.push(Expected {
            outcome,
            trades,
            bbo: model.bbo(),
        });
    }
    assert!(counts.iter().all(|&n| n > 0));
    assert!(
        counts.iter().zip(rejects).all(|(&n, r)| n > r),
        "each operation should succeed at least once"
    );
    assert!(fills > 0 && live_max <= CAP);
    let mut h = 0xcbf29ce484222325u64;
    for cmd in seed.iter().chain(&events) {
        for word in cmd.fields() {
            for b in word.to_le_bytes() {
                h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
            }
        }
    }
    let label = if bursty { "bursty" } else { "steady" };
    eprintln!(
        "all_orders/{label}: fingerprint={h:016x} events={} counts[limit,market,ioc,fok,post,modify,cancel]={counts:?} rejected={rejects:?} fills={fills} live_min={live_min} live_max={live_max} live_end={}",
        events.len(),
        model.live.len()
    );
    Fixture {
        seed,
        events,
        expected,
        remaining: model.live.iter().map(|o| o.id).collect(),
    }
}

pub(super) fn new_state() -> (OrderBook, Vec<Trade>) {
    (OrderBook::new(CAP, BASE, TICKS), Vec::with_capacity(CAP))
}
pub(super) fn seed(f: &Fixture, book: &mut OrderBook, trades: &mut Vec<Trade>) {
    trades.clear();
    for &cmd in &f.seed {
        assert_eq!(dispatch(book, trades, cmd), Outcome::Applied);
        assert!(trades.is_empty());
    }
}
pub(super) fn warm(book: &mut OrderBook, trades: &mut Vec<Trade>) {
    for id in 0..CAP as u64 {
        book.add_limit_order(id, Side::Ask, LAST, 1, trades)
            .unwrap();
    }
    for id in 0..CAP as u64 {
        assert!(book.cancel_order(id));
    }
}
pub(super) fn replay<const VERIFY: bool>(
    f: &Fixture,
    book: &mut OrderBook,
    trades: &mut Vec<Trade>,
) {
    for (i, &cmd) in f.events.iter().enumerate() {
        trades.clear();
        let got = dispatch(book, trades, cmd);
        if VERIFY {
            let expected = &f.expected[i];
            assert_eq!(got, expected.outcome, "event {i}: {cmd:?}");
            assert_eq!(
                trades.as_slice(),
                expected.trades.as_slice(),
                "event {i}: {cmd:?}"
            );
            assert_eq!(
                (book.best_bid(), book.best_ask()),
                expected.bbo,
                "event {i}: {cmd:?}"
            );
        } else {
            black_box(got);
            black_box(trades.as_slice());
        }
    }
    black_box(&*book);
}
pub(super) fn drain(f: &Fixture, book: &mut OrderBook, trades: &mut Vec<Trade>) {
    for &id in &f.remaining {
        assert!(book.cancel_order(id));
    }
    assert_eq!((book.best_bid(), book.best_ask()), (None, None));
    trades.clear();
}
pub(super) fn commands_per_round(f: &Fixture) -> usize {
    f.seed.len() + f.events.len() + f.remaining.len()
}
