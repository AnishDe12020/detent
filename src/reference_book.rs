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

#[cfg(test)]
impl OrderBook {
    fn assert_invariants(&self) {
        if let (Some((bid, _)), Some((ask, _))) = (self.best_bid(), self.best_ask()) {
            assert!(bid < ask, "Crossed book: bid {bid} >= ask {ask}");
        }

        // verify total_qty and ll integrity
        let mut resting_count = 0usize;
        for book_side in [&self.bids, &self.asks] {
            for (&price, level) in book_side {
                assert!(!level.is_empty(), "Empty PriceLevel left at {price}");
                let mut sum_qty = 0;
                let mut curr = level.head;
                let mut prev = NULL_IDX;

                while curr != NULL_IDX {
                    let order = self.slab.get(curr);
                    assert_eq!(order.price, price);
                    assert_eq!(order.prev, prev);
                    assert!(order.qty > 0);
                    sum_qty += order.qty;
                    resting_count += 1;
                    prev = curr;
                    curr = order.next;
                }
                assert_eq!(prev, level.tail);
                assert_eq!(sum_qty, level.total_qty);
            }
        }

        assert_eq!(self.index.len(), resting_count);
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Side;
    use proptest::prelude::*;

    // unit tests

    #[test]
    fn test_resting_orders_update_bbo() {
        let mut book = OrderBook::new(16);
        let mut trades = Vec::new();

        book.add_limit_order(1, Side::Bid, 100, 10, &mut trades);
        book.add_limit_order(2, Side::Bid, 101, 5, &mut trades);
        book.add_limit_order(3, Side::Ask, 105, 8, &mut trades);
        book.add_limit_order(4, Side::Ask, 104, 12, &mut trades);

        assert!(trades.is_empty());
        assert_eq!(book.best_bid(), Some((101, 5)));
        assert_eq!(book.best_ask(), Some((104, 12)));
    }

    #[test]
    fn test_fifo_matching_and_partial_fill() {
        let mut book = OrderBook::new(16);
        let mut trades = Vec::new();

        // FIFO so order 1 should fill before order 2
        book.add_limit_order(1, Side::Ask, 100, 10, &mut trades);
        book.add_limit_order(2, Side::Ask, 100, 15, &mut trades);

        // fills #1 fully and #2 partially
        book.add_limit_order(3, Side::Bid, 101, 18, &mut trades);

        assert_eq!(
            trades,
            vec![
                Trade {
                    maker_id: 1,
                    taker_id: 3,
                    price: 100,
                    qty: 10
                },
                Trade {
                    maker_id: 2,
                    taker_id: 3,
                    price: 100,
                    qty: 8
                },
            ]
        );
        assert_eq!(book.best_ask(), Some((100, 7)));
        assert_eq!(book.best_bid(), None);
    }

    #[test]
    fn test_mid_queue_cancel_and_cleanup() {
        let mut book = OrderBook::new(16);
        let mut trades = Vec::new();

        book.add_limit_order(1, Side::Bid, 100, 10, &mut trades);
        book.add_limit_order(2, Side::Bid, 100, 20, &mut trades);
        book.add_limit_order(3, Side::Bid, 100, 30, &mut trades);

        assert!(book.cancel_order(2));
        assert!(!book.cancel_order(2));
        assert_eq!(book.best_bid(), Some((100, 40)));

        // should fill #1 fully and #3 partially as #2 is deleted
        book.add_limit_order(4, Side::Ask, 100, 25, &mut trades);
        assert_eq!(
            trades,
            vec![
                Trade {
                    maker_id: 1,
                    taker_id: 4,
                    price: 100,
                    qty: 10
                },
                Trade {
                    maker_id: 3,
                    taker_id: 4,
                    price: 100,
                    qty: 15
                },
            ]
        );
        assert_eq!(book.best_bid(), Some((100, 15)));
    }

    // invariant fuzzing

    #[derive(Debug, Clone)]
    enum Action {
        Add {
            is_bid: bool,
            price: Price,
            qty: Qty,
        },
        Cancel {
            order_id_offset: usize,
        },
    }

    fn action_strategy() -> impl Strategy<Value = Action> {
        prop_oneof![
            3 => (any::<bool>(), 95u64..=105u64, 1u64..=50u64)
                .prop_map(|(is_bid, price, qty)| Action::Add { is_bid, price, qty }),
            1 => (0usize..200usize)
                .prop_map(|order_id_offset| Action::Cancel { order_id_offset }),
        ]
    }

    proptest! {
        #[test]
        fn fuzz_order_book_invariants(actions in prop::collection::vec(action_strategy(), 1..300)) {
            let mut book = OrderBook::new(512);
            let mut trades = Vec::new();
            let mut next_id: OrderId = 1;

            for action in actions {
                trades.clear();
                match action {
                    Action::Add { is_bid, price, qty } => {
                        let side = if is_bid { Side::Bid } else { Side::Ask };
                        book.add_limit_order(next_id, side, price, qty, &mut trades);
                        next_id += 1;
                    }
                    Action::Cancel { order_id_offset } => {
                        if next_id > 1 {
                            let target = (order_id_offset as u64 % (next_id - 1)) + 1;
                            book.cancel_order(target);
                        }
                    }
                }
                book.assert_invariants();
            }
        }
    }
}
