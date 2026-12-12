pub(super) use super::super::engine::dispatch;
pub use super::super::engine::{Command, Outcome};
use super::{Bbo, OrderBook, OrderError, OrderId, Price, Qty, Quote, Side, Trade};

#[derive(Clone, Copy, Debug)]
pub(super) struct Resting {
    pub(super) id: OrderId,
    pub(super) side: Side,
    pub(super) price: Price,
    pub(super) qty: Qty,
}

fn eligible(side: Side, limit: Price, maker: Resting) -> bool {
    maker.side != side
        && match side {
            Side::Bid => maker.price <= limit,
            Side::Ask => maker.price >= limit,
        }
}

pub struct Model {
    pub(super) live: Vec<Resting>, // insertion order, including after cancel/re-entry
    cap: usize,
    pub(super) base: Price,
    pub(super) last: Price,
}

impl Model {
    pub(crate) fn new(cap: usize, base: Price, ticks: usize) -> Self {
        Self {
            live: Vec::new(),
            cap,
            base,
            last: base + (ticks as u64 - 1),
        }
    }
    pub(crate) fn position(&self, id: OrderId) -> Option<usize> {
        self.live.iter().position(|o| o.id == id)
    }
    pub(crate) fn quote(&self, side: Side) -> Quote {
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
    pub(crate) fn bbo(&self) -> Bbo {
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
    pub fn snapshot(&self) -> Vec<(Side, Price, OrderId, Qty)> {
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
    pub(crate) fn apply(
        &mut self,
        cmd: Command,
        available: usize,
        trades: &mut Vec<Trade>,
    ) -> Outcome {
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
