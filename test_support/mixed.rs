use super::{
    BASE, Bbo, CAP, EVENTS, LAST, MID, OrderId, Price, Qty, Rng, Side, TICKS, Trade,
    model::{Command, Model, Outcome},
    opposite,
};

const SEED_LEVELS: u64 = 256;
const SEED_ORDERS_PER_LEVEL: u64 = 8;

#[derive(Clone, Copy, Debug)]
pub enum Event {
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

pub struct Expected {
    pub trades: Vec<Trade>,
    pub bbo: Bbo,
}
pub struct Fixture {
    pub seed: Vec<Event>,
    pub events: Vec<Event>,
    pub expected: Vec<Expected>,
    pub remaining: Vec<OrderId>,
    pub max_fills: usize,
}

fn apply(model: &mut Model, event: Event) -> Vec<Trade> {
    let (cmd, wanted) = match event {
        Event::Add {
            id,
            side,
            price,
            qty,
        } => (Command::Limit(id, side, price, qty), Outcome::Applied),
        Event::Cancel { id } => (Command::Cancel(id), Outcome::Cancelled(true)),
    };
    let mut trades = Vec::new();
    assert_eq!(model.apply(cmd, CAP, &mut trades), wanted, "{event:?}");
    trades
}

// A reproducibility fingerprint, not a cryptographic hash.
pub fn fingerprint(events: impl IntoIterator<Item = Event>) -> u64 {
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

pub fn build_fixture(bursty: bool) -> Fixture {
    let mut rng = Rng(0xdecafbad12345678);
    let mut model = Model::new(CAP, BASE, TICKS);
    let mut full_fills = 0;
    let mut partial_fills = 0;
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
                assert!(apply(&mut model, event).is_empty());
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
        let trades = apply(&mut model, event);
        // Every fill but the last fully consumes its maker. The last is
        // partial iff its maker is still resting.
        let partial = trades
            .last()
            .is_some_and(|t| model.position(t.maker_id).is_some());
        full_fills += trades.len() - usize::from(partial);
        partial_fills += usize::from(partial);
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
    assert!(live_max <= CAP);
    assert!(
        cancels > 0 && matched_adds > 0 && full_fills > 0 && partial_fills > 0 && bbo_moves > 0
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
        full_fills,
        partial_fills,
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
