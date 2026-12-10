use std::collections::{BTreeMap, HashMap};

use crate::{
    slab::OrderSlab,
    types::{NULL_IDX, Order, OrderId, Price, Qty, Side, SlabIdx},
};

pub struct PriceLevel {
    head: SlabIdx,
    tail: SlabIdx,
    total_qty: Qty,
}

pub struct OrderBook {
    bids: BTreeMap<Price, PriceLevel>,
    asks: BTreeMap<Price, PriceLevel>,
    index: HashMap<OrderId, SlabIdx>,
    slab: OrderSlab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trade {
    pub maker_id: OrderId,
    pub taker_id: OrderId,
    pub price: Price,
    pub qty: Qty,
}

impl PriceLevel {
    pub fn new() -> Self {
        Self {
            head: NULL_IDX,
            tail: NULL_IDX,
            total_qty: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.head == NULL_IDX
    }

    pub fn push_back(&mut self, idx: SlabIdx, slab: &mut OrderSlab) {
        let order: &mut Order = slab.get_mut(idx);
        self.total_qty += order.qty;

        if self.head == NULL_IDX {
            self.head = idx;
            self.tail = idx;

            order.prev = NULL_IDX;
            order.next = NULL_IDX;
        } else {
            let old_tail = self.tail;
            slab.get_mut(old_tail).next = idx;
            slab.get_mut(idx).prev = old_tail;
            slab.get_mut(idx).next = NULL_IDX;
            self.tail = idx;
        }
    }

    pub fn unlink(&mut self, idx: SlabIdx, slab: &mut OrderSlab) {
        let order = slab.get(idx);

        let p = order.prev;
        let n = order.next;
        let q = order.qty;

        self.total_qty -= q;

        if p != NULL_IDX {
            slab.get_mut(p).next = n;
        } else {
            self.head = n;
        }

        if n != NULL_IDX {
            slab.get_mut(n).prev = p;
        } else {
            self.tail = p;
        }

        slab.get_mut(idx).prev = NULL_IDX;
        slab.get_mut(idx).next = NULL_IDX;
    }
}

impl OrderBook {
    pub fn new(cap: usize) -> Self {
        Self {
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            index: HashMap::new(),
            slab: OrderSlab::with_capacity(cap),
        }
    }

    pub fn add_limit_order(
        &mut self,
        id: OrderId,
        side: Side,
        price: Price,
        mut qty: Qty,
        trades: &mut Vec<Trade>,
    ) {
        match side {
            Side::Bid => {
                while qty > 0 {
                    let Some(mut entry) = self.asks.first_entry() else {
                        break;
                    };

                    if *entry.key() > price {
                        break;
                    }

                    Self::match_against_level(
                        entry.get_mut(),
                        id,
                        &mut qty,
                        &mut self.slab,
                        &mut self.index,
                        trades,
                    );

                    if entry.get().is_empty() {
                        entry.remove();
                    }
                }
            }
            Side::Ask => {
                while qty > 0 {
                    let Some(mut entry) = self.bids.last_entry() else {
                        break;
                    };

                    if *entry.key() < price {
                        break;
                    }

                    Self::match_against_level(
                        entry.get_mut(),
                        id,
                        &mut qty,
                        &mut self.slab,
                        &mut self.index,
                        trades,
                    );

                    if entry.get().is_empty() {
                        entry.remove();
                    }
                }
            }
        }

        if qty > 0 {
            let idx = self.slab.insert(Order {
                id,
                price,
                qty,
                side,
                prev: NULL_IDX,
                next: NULL_IDX,
            });
            self.index.insert(id, idx);

            let book_side = match side {
                Side::Bid => &mut self.bids,
                Side::Ask => &mut self.asks,
            };
            book_side
                .entry(price)
                .or_insert_with(PriceLevel::new)
                .push_back(idx, &mut self.slab);
        }
    }

    fn match_against_level(
        level: &mut PriceLevel,
        taker_id: OrderId,
        qty: &mut Qty,
        slab: &mut OrderSlab,
        index: &mut HashMap<OrderId, SlabIdx>,
        trades: &mut Vec<Trade>,
    ) {
        while *qty > 0 && level.head != NULL_IDX {
            let resting_idx = level.head;

            let (maker_id, trade_price, fill_qty, fully_filled) = {
                let resting = slab.get_mut(resting_idx);
                let fill = (*qty).min(resting.qty);
                resting.qty -= fill;
                (resting.id, resting.price, fill, resting.qty == 0)
            };

            *qty -= fill_qty;
            level.total_qty -= fill_qty;

            trades.push(Trade {
                maker_id,
                taker_id,
                price: trade_price,
                qty: fill_qty,
            });

            if fully_filled {
                level.unlink(resting_idx, slab);
                index.remove(&maker_id);
                slab.remove(resting_idx);
            }
        }
    }

    pub fn cancel_order(&mut self, id: OrderId) -> bool {
        let Some(idx) = self.index.remove(&id) else {
            return false;
        };

        let (side, price) = {
            let order = self.slab.get(idx);
            (order.side, order.price)
        };

        let book_side = match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        };

        if let Some(level) = book_side.get_mut(&price) {
            level.unlink(idx, &mut self.slab);
            if level.is_empty() {
                book_side.remove(&price);
            }
        }

        self.slab.remove(idx);
        true
    }

    pub fn best_bid(&self) -> Option<(Price, Qty)> {
        self.bids
            .last_key_value()
            .map(|(&price, level)| (price, level.total_qty))
    }

    pub fn best_ask(&self) -> Option<(Price, Qty)> {
        self.asks
            .first_key_value()
            .map(|(&price, level)| (price, level.total_qty))
    }
}

impl OrderBook {
    pub(crate) fn snapshot(&self) -> Vec<(Side, Price, OrderId, Qty)> {
        let mut result = Vec::new();

        for (side, book_side) in [(Side::Bid, &self.bids), (Side::Ask, &self.asks)] {
            for (&price, level) in book_side {
                let mut curr = level.head;

                while curr != NULL_IDX {
                    let order = self.slab.get(curr);

                    result.push((side, price, order.id, order.qty));

                    curr = order.next;
                }
            }
        }

        result
    }
}
