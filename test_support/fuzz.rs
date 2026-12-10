use super::{
    OrderBook, OrderId, Price, Qty, Rng, Trade,
    model::{Command, Model, dispatch},
};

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

pub fn verify_random(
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
