use super::{
    BASE, Bbo, CAP, EVENTS, LAST, MID, OrderBook, OrderId, Price, Rng, Side, TICKS, Trade,
    model::{Command, Model, Outcome, dispatch},
    opposite,
};
use std::hint::black_box;

#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    not(feature = "allocation-check")
))]
pub mod measure;

#[cfg(all(target_os = "linux", not(feature = "allocation-check")))]
pub mod pipeline;

// New benchmark fixture. Keep the original M1-compatible mixed traces intact.
struct Expected {
    outcome: Outcome,
    trades: Vec<Trade>,
    bbo: Bbo,
}
pub struct Fixture {
    seed: Vec<Command>,
    events: Vec<Command>,
    expected: Vec<Expected>,
    remaining: Vec<OrderId>,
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

pub fn build_fixture(bursty: bool) -> Fixture {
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

pub fn new_state() -> (OrderBook, Vec<Trade>) {
    (OrderBook::new(CAP, BASE, TICKS), Vec::with_capacity(CAP))
}
pub fn seed(f: &Fixture, book: &mut OrderBook, trades: &mut Vec<Trade>) {
    trades.clear();
    for &cmd in &f.seed {
        assert_eq!(dispatch(book, trades, cmd), Outcome::Applied);
        assert!(trades.is_empty());
    }
}
pub fn warm(book: &mut OrderBook, trades: &mut Vec<Trade>) {
    for id in 0..CAP as u64 {
        book.add_limit_order(id, Side::Ask, LAST, 1, trades)
            .unwrap();
    }
    for id in 0..CAP as u64 {
        assert!(book.cancel_order(id));
    }
}
pub fn replay<const VERIFY: bool>(f: &Fixture, book: &mut OrderBook, trades: &mut Vec<Trade>) {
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
pub fn drain(f: &Fixture, book: &mut OrderBook, trades: &mut Vec<Trade>) {
    for &id in &f.remaining {
        assert!(book.cancel_order(id));
    }
    assert_eq!((book.best_bid(), book.best_ask()), (None, None));
    trades.clear();
}
pub fn commands_per_round(f: &Fixture) -> usize {
    f.seed.len() + f.events.len() + f.remaining.len()
}
