use crate::{
    index::OrderIndex,
    side::BookSide,
    slab::OrderSlab,
    types::{NULL_IDX, Order, OrderId, Price, Qty, Side, SlabIdx},
};

#[cfg(test)]
#[path = "../test_support/m5_semantics.rs"]
mod m5_semantics;

pub struct PriceLevel {
    head: SlabIdx,
    tail: SlabIdx,
    pub total_qty: Qty,
}

pub struct OrderBook {
    bids: BookSide,
    asks: BookSide,
    index: OrderIndex,
    slab: OrderSlab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trade {
    pub maker_id: OrderId,
    pub taker_id: OrderId,
    pub price: Price,
    pub qty: Qty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderError {
    DuplicateId,
    InvalidPrice,
    InvalidQuantity,
    CapacityExceeded,
    QuantityOverflow,
    TradeBufferTooSmall,
    UnknownOrder,
    InsufficientLiquidity,
    WouldCross,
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
    pub fn new(cap: usize, base_price: Price, num_ticks: usize) -> Self {
        Self {
            bids: BookSide::new(Side::Bid, base_price, num_ticks),
            asks: BookSide::new(Side::Ask, base_price, num_ticks),
            index: OrderIndex::new(cap),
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
    ) -> Result<(), OrderError> {
        if qty == 0 {
            return Err(OrderError::InvalidQuantity);
        }

        let own_side = match side {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        };

        let price_idx = own_side
            .try_price_to_idx(price)
            .ok_or(OrderError::InvalidPrice)?;

        if self.index.contains_key(&id) {
            return Err(OrderError::DuplicateId);
        }

        own_side
            .qty_at(price_idx)
            .checked_add(qty)
            .ok_or(OrderError::QuantityOverflow)?;

        let full = self.slab.is_full();

        let max_fills = qty.min(self.index.len() as Qty) as usize;
        let available = trades.capacity() - trades.len();
        let lacks_output = max_fills > available;

        if full || lacks_output {
            let crosses = match side {
                Side::Bid => self.best_ask().is_some_and(|(ask, _)| price >= ask),

                Side::Ask => self.best_bid().is_some_and(|(bid, _)| price <= bid),
            };

            if full && !crosses {
                return Err(OrderError::CapacityExceeded);
            }

            if crosses && lacks_output {
                return Err(OrderError::TradeBufferTooSmall);
            }
        }

        self.match_order(id, side, price, &mut qty, trades);

        if qty > 0 {
            self.rest_order(id, side, price, qty);
        }

        Ok(())
    }

    #[inline]
    pub fn add_market_order(
        &mut self,
        id: OrderId,
        side: Side,
        qty: Qty,
        trades: &mut Vec<Trade>,
    ) -> Result<Qty, OrderError> {
        self.execute_immediate(id, side, None, qty, trades)
    }

    #[inline]
    pub fn add_ioc_order(
        &mut self,
        id: OrderId,
        side: Side,
        price: Price,
        qty: Qty,
        trades: &mut Vec<Trade>,
    ) -> Result<Qty, OrderError> {
        self.execute_immediate(id, side, Some(price), qty, trades)
    }

    pub fn add_fok_order(
        &mut self,
        id: OrderId,
        side: Side,
        price: Price,
        mut qty: Qty,
        trades: &mut Vec<Trade>,
    ) -> Result<(), OrderError> {
        if qty == 0 {
            return Err(OrderError::InvalidQuantity);
        }

        let limit_idx = self
            .bids
            .try_price_to_idx(price)
            .ok_or(OrderError::InvalidPrice)?;

        if self.index.contains_key(&id) {
            return Err(OrderError::DuplicateId);
        }

        let opposite_side = match side {
            Side::Bid => &self.asks,
            Side::Ask => &self.bids,
        };

        if !opposite_side.can_fill_at(limit_idx, qty) {
            return Err(OrderError::InsufficientLiquidity);
        }

        let max_fills = qty.min(self.index.len() as Qty) as usize;

        let available = trades.capacity() - trades.len();

        if max_fills > available {
            return Err(OrderError::TradeBufferTooSmall);
        }

        self.match_order(id, side, price, &mut qty, trades);

        assert_eq!(qty, 0, "FOK order should be fully filled");

        Ok(())
    }

    pub fn add_post_only_order(
        &mut self,
        id: OrderId,
        side: Side,
        price: Price,
        qty: Qty,
    ) -> Result<(), OrderError> {
        if qty == 0 {
            return Err(OrderError::InvalidQuantity);
        }

        let own_side = match side {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        };

        let price_idx = own_side
            .try_price_to_idx(price)
            .ok_or(OrderError::InvalidPrice)?;

        if self.index.contains_key(&id) {
            return Err(OrderError::DuplicateId);
        }

        let crosses = match side {
            Side::Bid => self.best_ask().is_some_and(|(ask, _)| price >= ask),
            Side::Ask => self.best_bid().is_some_and(|(bid, _)| price <= bid),
        };

        if crosses {
            return Err(OrderError::WouldCross);
        }

        own_side
            .qty_at(price_idx)
            .checked_add(qty)
            .ok_or(OrderError::QuantityOverflow)?;

        if self.slab.is_full() {
            return Err(OrderError::CapacityExceeded);
        }

        self.rest_order(id, side, price, qty);

        Ok(())
    }

    pub fn modify_order(
        &mut self,
        id: OrderId,
        new_price: Price,
        mut new_qty: Qty,
        trades: &mut Vec<Trade>,
    ) -> Result<(), OrderError> {
        if new_qty == 0 {
            return Err(OrderError::InvalidQuantity);
        }

        let idx = *self.index.get(&id).ok_or(OrderError::UnknownOrder)?;

        let (side, old_price, old_qty) = {
            let order = self.slab.get(idx);
            (order.side, order.price, order.qty)
        };

        let own_side = match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        };

        let price_idx = own_side
            .try_price_to_idx(new_price)
            .ok_or(OrderError::InvalidPrice)?;

        if new_price == old_price && new_qty <= old_qty {
            if new_qty < old_qty {
                own_side.reduce_order_at(price_idx, idx, new_qty, &mut self.slab);
            }

            return Ok(());
        }

        let mut target_qty = own_side.qty_at(price_idx);

        if new_price == old_price {
            target_qty -= old_qty;
        }

        target_qty
            .checked_add(new_qty)
            .ok_or(OrderError::QuantityOverflow)?;

        let max_fills = new_qty.min((self.index.len() - 1) as Qty) as usize;

        let available = trades.capacity() - trades.len();

        if max_fills > available {
            let crosses = match side {
                Side::Bid => self.best_ask().is_some_and(|(ask, _)| new_price >= ask),

                Side::Ask => self.best_bid().is_some_and(|(bid, _)| new_price <= bid),
            };

            if crosses {
                return Err(OrderError::TradeBufferTooSmall);
            }
        }

        assert!(self.cancel_order(id));

        self.match_order(id, side, new_price, &mut new_qty, trades);

        if new_qty > 0 {
            self.rest_order(id, side, new_price, new_qty);
        }

        Ok(())
    }

    #[inline]
    fn execute_immediate(
        &mut self,
        id: OrderId,
        side: Side,
        limit: Option<Price>,
        mut qty: Qty,
        trades: &mut Vec<Trade>,
    ) -> Result<Qty, OrderError> {
        if qty == 0 {
            return Err(OrderError::InvalidQuantity);
        }

        let price = match limit {
            Some(price) => {
                self.bids
                    .try_price_to_idx(price)
                    .ok_or(OrderError::InvalidPrice)?;

                price
            }
            None => match side {
                Side::Bid => Price::MAX,
                Side::Ask => Price::MIN,
            },
        };

        if self.index.contains_key(&id) {
            return Err(OrderError::DuplicateId);
        }

        let max_fills = qty.min(self.index.len() as Qty) as usize;
        let available = trades.capacity() - trades.len();

        if max_fills > available {
            let crosses = match side {
                Side::Bid => self.best_ask().is_some_and(|(ask, _)| price >= ask),

                Side::Ask => self.best_bid().is_some_and(|(bid, _)| price <= bid),
            };

            if crosses {
                return Err(OrderError::TradeBufferTooSmall);
            }
        }

        self.match_order(id, side, price, &mut qty, trades);

        Ok(qty)
    }

    #[inline]
    fn match_order(
        &mut self,
        id: OrderId,
        side: Side,
        price: Price,
        qty: &mut Qty,
        trades: &mut Vec<Trade>,
    ) {
        match side {
            Side::Bid => {
                while *qty > 0 {
                    let Some((ask_price, level)) = self.asks.best_level_mut() else {
                        break;
                    };

                    if ask_price > price {
                        break;
                    }

                    Self::match_against_level(
                        level,
                        id,
                        qty,
                        &mut self.slab,
                        &mut self.index,
                        trades,
                    );

                    self.asks.pop_best_if_empty();
                }
            }
            Side::Ask => {
                while *qty > 0 {
                    let Some((bid_price, level)) = self.bids.best_level_mut() else {
                        break;
                    };

                    if bid_price < price {
                        break;
                    }

                    Self::match_against_level(
                        level,
                        id,
                        qty,
                        &mut self.slab,
                        &mut self.index,
                        trades,
                    );

                    self.bids.pop_best_if_empty();
                }
            }
        }
    }

    fn match_against_level(
        level: &mut PriceLevel,
        taker_id: OrderId,
        qty: &mut Qty,
        slab: &mut OrderSlab,
        index: &mut OrderIndex,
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

            debug_assert!(trades.len() < trades.capacity());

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

    #[inline]
    fn rest_order(&mut self, id: OrderId, side: Side, price: Price, qty: Qty) {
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

        book_side.add_order(price, idx, &mut self.slab);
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

        book_side.remove_order(price, idx, &mut self.slab);
        self.slab.remove(idx);

        true
    }

    pub fn best_bid(&self) -> Option<(Price, Qty)> {
        self.bids.best()
    }

    pub fn best_ask(&self) -> Option<(Price, Qty)> {
        self.asks.best()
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
            book_side.assert_bitmap_invariants();

            for (price, level) in book_side.iter_levels() {
                if level.is_empty() {
                    assert_eq!(level.tail, NULL_IDX);
                    assert_eq!(level.total_qty, 0);
                    continue;
                }
                let mut sum_qty = 0;
                let mut curr = level.head;
                let mut prev = NULL_IDX;

                while curr != NULL_IDX {
                    let order = self.slab.get(curr);
                    assert_eq!(order.price, price);
                    assert_eq!(order.prev, prev);
                    assert!(order.qty > 0);
                    assert_eq!(self.index.get(&order.id), Some(&curr));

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

    fn snapshot(&self) -> Vec<(Side, Price, OrderId, Qty)> {
        let mut result = Vec::with_capacity(512);

        for (side, book_side) in [(Side::Bid, &self.bids), (Side::Ask, &self.asks)] {
            for (price, level) in book_side.iter_levels() {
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

    use crate::reference_book::OrderBook as ReferenceBook;

    // unit tests

    #[test]
    fn test_resting_orders_update_bbo() {
        let mut book = OrderBook::new(16, 64, 128);
        let mut trades = Vec::with_capacity(512);

        book.add_limit_order(1, Side::Bid, 100, 10, &mut trades)
            .unwrap();
        book.add_limit_order(2, Side::Bid, 101, 5, &mut trades)
            .unwrap();
        book.add_limit_order(3, Side::Ask, 105, 8, &mut trades)
            .unwrap();
        book.add_limit_order(4, Side::Ask, 104, 12, &mut trades)
            .unwrap();

        assert!(trades.is_empty());
        assert_eq!(book.best_bid(), Some((101, 5)));
        assert_eq!(book.best_ask(), Some((104, 12)));
    }

    #[test]
    fn test_fifo_matching_and_partial_fill() {
        let mut book = OrderBook::new(16, 64, 128);
        let mut trades = Vec::with_capacity(512);

        // FIFO so order 1 should fill before order 2
        book.add_limit_order(1, Side::Ask, 100, 10, &mut trades)
            .unwrap();
        book.add_limit_order(2, Side::Ask, 100, 15, &mut trades)
            .unwrap();

        // fills #1 fully and #2 partially
        book.add_limit_order(3, Side::Bid, 101, 18, &mut trades)
            .unwrap();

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
        let mut book = OrderBook::new(16, 64, 128);
        let mut trades = Vec::with_capacity(512);

        book.add_limit_order(1, Side::Bid, 100, 10, &mut trades)
            .unwrap();
        book.add_limit_order(2, Side::Bid, 100, 20, &mut trades)
            .unwrap();
        book.add_limit_order(3, Side::Bid, 100, 30, &mut trades)
            .unwrap();

        assert!(book.cancel_order(2));
        assert!(!book.cancel_order(2));
        assert_eq!(book.best_bid(), Some((100, 40)));

        // should fill #1 fully and #3 partially as #2 is deleted
        book.add_limit_order(4, Side::Ask, 100, 25, &mut trades)
            .unwrap();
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
        let prices = prop_oneof![
            3 => 95u64..=105u64,
            2 => 64u64..=320u64,
            1 => prop::sample::select(vec![
                64u64, 127, 128, 191, 192,
                255, 256, 319, 320,
            ]),
        ];

        prop_oneof![
            3 => (any::<bool>(), prices, 1u64..=50u64)
                .prop_map(|(is_bid, price, qty)| Action::Add {
                    is_bid,
                    price,
                    qty,
                }),
            1 => (0usize..200usize)
                .prop_map(|order_id_offset| Action::Cancel {
                    order_id_offset,
                }),
        ]
    }

    proptest! {
        #[test]
        fn fuzz_order_book_invariants(actions in prop::collection::vec(action_strategy(), 1..300)) {
            let mut book = OrderBook::new(512, 64, 257);
            let mut trades = Vec::with_capacity(512);
            let mut next_id: OrderId = 1;

            for action in actions {
                trades.clear();
                match action {
                    Action::Add { is_bid, price, qty } => {
                        let side = if is_bid { Side::Bid } else { Side::Ask };
                        book.add_limit_order(next_id, side, price, qty, &mut trades).unwrap();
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

        #[test]
        fn fuzz_differential(
            actions in prop::collection::vec(action_strategy(), 1..300)
        ) {
            let mut book = OrderBook::new(512, 64, 257);
            let mut reference = ReferenceBook::new(512);

            let mut trades = Vec::with_capacity(512);
            let mut ref_trades = Vec::new();
            let mut next_id: OrderId = 1;

            for action in actions {
                trades.clear();
                ref_trades.clear();

                match action {
                    Action::Add { is_bid, price, qty } => {
                        let side = if is_bid {
                            Side::Bid
                        } else {
                            Side::Ask
                        };

                        book.add_limit_order(
                            next_id, side, price, qty, &mut trades,
                        ).unwrap();

                        reference.add_limit_order(
                            next_id, side, price, qty, &mut ref_trades,
                        );

                        next_id += 1;
                    }
                    Action::Cancel { order_id_offset } => {
                        if next_id > 1 {
                            let target =
                                (order_id_offset as u64 % (next_id - 1)) + 1;

                            prop_assert_eq!(
                                book.cancel_order(target),
                                reference.cancel_order(target),
                            );
                        }
                    }
                }

                prop_assert_eq!(trades.len(), ref_trades.len());

                for (a, b) in trades.iter().zip(ref_trades.iter()) {
                    prop_assert_eq!(a.maker_id, b.maker_id);
                    prop_assert_eq!(a.taker_id, b.taker_id);
                    prop_assert_eq!(a.price, b.price);
                    prop_assert_eq!(a.qty, b.qty);
                }

                prop_assert_eq!(book.best_bid(), reference.best_bid());
                prop_assert_eq!(book.best_ask(), reference.best_ask());
                prop_assert_eq!(book.snapshot(), reference.snapshot());

                book.assert_invariants();
            }
        }

        #[test]
        fn fuzz_all_order_types(
            seed in any::<u64>(),
            cap in 0usize..=16,
            ticks in prop::sample::select(vec![
                1usize, 63, 64, 65, 128, 193, 257
            ]),
            base_mode in 0u8..3,
            output_slots in 0usize..=16,
        ) {

            let base = match base_mode {
                0 => 0,
                1 => 10_000,
                _ => u64::MAX - (ticks as u64 - 1),
            };

            super::m5_semantics::verify_random(
                seed,
                cap,
                base,
                ticks,
                output_slots,
                |book, model| {
                    book.assert_invariants();
                    assert_eq!(
                        book.snapshot(),
                        model.snapshot()
                    );
                },
            )
        }
    }

    #[test]
    fn test_bitmap_sparse_cancellation() {
        for side in [Side::Ask, Side::Bid] {
            let mut book = OrderBook::new(16, 1000, 193);
            let mut trades = Vec::with_capacity(512);

            // deliberately skip 1128-1191
            let prices = match side {
                Side::Ask => [1000, 1063, 1064, 1192],
                Side::Bid => [1192, 1064, 1063, 1000],
            };

            let best = |book: &OrderBook| match side {
                Side::Ask => book.best_ask(),
                Side::Bid => book.best_bid(),
            };

            for (i, &price) in prices.iter().enumerate().rev() {
                book.add_limit_order(i as OrderId + 1, side, price, 10, &mut trades)
                    .unwrap();
                assert_eq!(best(&book), Some((price, 10)));
                book.assert_invariants();
            }

            for (i, &price) in prices.iter().enumerate() {
                assert_eq!(best(&book), Some((price, 10)));
                assert!(book.cancel_order(i as OrderId + 1));
                book.assert_invariants();
            }

            assert_eq!(best(&book), None);
            assert!(trades.is_empty());

            book.add_limit_order(99, side, 1064, 5, &mut trades)
                .unwrap();
            assert_eq!(best(&book), Some((1064, 5)));
            book.assert_invariants();
        }
    }

    #[test]
    fn test_bitmap_multi_level_sweep() {
        for side in [Side::Ask, Side::Bid] {
            let mut book = OrderBook::new(16, 1000, 193);
            let mut trades = Vec::with_capacity(512);

            let (prices, taker_side) = match side {
                Side::Ask => ([1000, 1063, 1064, 1192], Side::Bid),
                Side::Bid => ([1192, 1064, 1063, 1000], Side::Ask),
            };

            for (i, &price) in prices.iter().enumerate() {
                book.add_limit_order(i as OrderId + 1, side, price, 10, &mut trades)
                    .unwrap();
            }

            // one order to consume all
            book.add_limit_order(99, taker_side, prices[3], 40, &mut trades)
                .unwrap();

            assert_eq!(trades.len(), 4);

            for (i, trade) in trades.iter().enumerate() {
                assert_eq!(trade.maker_id, i as OrderId + 1);
                assert_eq!(trade.taker_id, 99);
                assert_eq!(trade.price, prices[i]);
                assert_eq!(trade.qty, 10);
            }

            assert_eq!(book.best_bid(), None);
            assert_eq!(book.best_ask(), None);
            book.assert_invariants();
        }
    }

    #[test]
    fn test_rejection_atomicity() {
        let mut book = OrderBook::new(1, 64, 128);
        let mut trades = Vec::with_capacity(512);

        book.add_limit_order(1, Side::Ask, 100, u64::MAX, &mut trades)
            .unwrap();

        let before = book.snapshot();

        let cases = [
            (1, Side::Bid, 100, 10, OrderError::DuplicateId),
            (2, Side::Bid, 63, 10, OrderError::InvalidPrice),
            (2, Side::Bid, 192, 10, OrderError::InvalidPrice),
            (2, Side::Bid, 100, 0, OrderError::InvalidQuantity),
            (2, Side::Ask, 100, 1, OrderError::QuantityOverflow),
            (2, Side::Bid, 99, 10, OrderError::CapacityExceeded),
        ];

        for (id, side, price, qty, error) in cases {
            assert_eq!(
                book.add_limit_order(id, side, price, qty, &mut trades),
                Err(error)
            );

            assert_eq!(book.snapshot(), before);
            assert!(trades.is_empty());
            book.assert_invariants();
        }
    }

    #[test]
    fn test_full_slab_crossing() {
        for maker_side in [Side::Ask, Side::Bid] {
            let taker_side = match maker_side {
                Side::Ask => Side::Bid,
                Side::Bid => Side::Ask,
            };

            let mut book = OrderBook::new(1, 64, 128);
            let mut trades = Vec::with_capacity(512);

            book.add_limit_order(1, maker_side, 100, 10, &mut trades)
                .unwrap();

            // partial fill, full slab
            book.add_limit_order(2, taker_side, 100, 5, &mut trades)
                .unwrap();

            book.assert_invariants();

            // slot becomes available
            book.add_limit_order(3, taker_side, 100, 5, &mut trades)
                .unwrap();

            assert_eq!(book.best_bid(), None);
            assert_eq!(book.best_ask(), None);

            book.add_limit_order(1, maker_side, 100, 10, &mut trades)
                .unwrap();

            // consume maker and reuse its slot
            book.add_limit_order(4, taker_side, 100, 15, &mut trades)
                .unwrap();

            assert_eq!(book.snapshot(), vec![(taker_side, 100, 4, 5)]);

            book.assert_invariants();
        }
    }

    #[test]
    fn test_trade_output_capacity() {
        let mut book = OrderBook::new(4, 64, 128);
        let mut trades = Vec::new();

        book.add_limit_order(1, Side::Ask, 100, 1, &mut trades)
            .unwrap();

        book.add_limit_order(2, Side::Ask, 101, 1, &mut trades)
            .unwrap();

        let before = book.snapshot();

        assert_eq!(
            book.add_limit_order(3, Side::Bid, 101, 2, &mut trades),
            Err(OrderError::TradeBufferTooSmall)
        );

        assert_eq!(book.snapshot(), before);
        assert!(trades.is_empty());

        trades.reserve_exact(2);
        let capacity = trades.capacity();

        book.add_limit_order(3, Side::Bid, 101, 2, &mut trades)
            .unwrap();

        assert_eq!(trades.len(), 2);
        assert_eq!(trades[0].maker_id, 1);
        assert_eq!(trades[1].maker_id, 2);
        assert_eq!(trades.capacity(), capacity);
        assert_eq!(book.best_ask(), None);

        book.assert_invariants();
    }

    #[test]
    fn test_market_order_sweep() {
        for side in [Side::Bid, Side::Ask] {
            let maker_side = match side {
                Side::Bid => Side::Ask,
                Side::Ask => Side::Bid,
            };

            let prices = match side {
                Side::Bid => [100, 101],
                Side::Ask => [101, 100],
            };

            let mut book = OrderBook::new(2, 64, 128);
            let mut trades = Vec::with_capacity(2);

            book.add_limit_order(1, maker_side, prices[0], 10, &mut trades)
                .unwrap();

            book.add_limit_order(2, maker_side, prices[1], 15, &mut trades)
                .unwrap();

            let remaining = book.add_market_order(3, side, 30, &mut trades).unwrap();

            assert_eq!(remaining, 5);
            assert_eq!(trades.len(), 2);

            assert_eq!(trades[0].maker_id, 1);
            assert_eq!(trades[0].price, prices[0]);
            assert_eq!(trades[0].qty, 10);

            assert_eq!(trades[1].maker_id, 2);
            assert_eq!(trades[1].price, prices[1]);
            assert_eq!(trades[1].qty, 15);

            assert_eq!(book.best_bid(), None);
            assert_eq!(book.best_ask(), None);

            book.assert_invariants();
        }
    }

    #[test]
    fn test_ioc_order() {
        for side in [Side::Bid, Side::Ask] {
            let (maker_side, prices, passive_price) = match side {
                Side::Bid => (Side::Ask, [100, 101], 99),
                Side::Ask => (Side::Bid, [101, 100], 102),
            };

            let mut book = OrderBook::new(2, 64, 128);
            let mut trades = Vec::new();

            book.add_limit_order(1, maker_side, prices[0], 5, &mut trades)
                .unwrap();

            book.add_limit_order(2, maker_side, prices[1], 7, &mut trades)
                .unwrap();

            let before = book.snapshot();

            assert_eq!(
                book.add_ioc_order(3, side, passive_price, 10, &mut trades,),
                Ok(10)
            );

            assert_eq!(
                book.add_ioc_order(3, side, prices[0], 10, &mut trades,),
                Err(OrderError::TradeBufferTooSmall)
            );

            assert_eq!(book.snapshot(), before);
            assert!(trades.is_empty());

            trades.reserve_exact(2);

            assert_eq!(
                book.add_ioc_order(3, side, prices[0], 10, &mut trades,),
                Ok(5)
            );

            assert_eq!(trades.len(), 1);
            assert_eq!(trades[0].maker_id, 1);
            assert_eq!(trades[0].qty, 5);
            assert_eq!(trades[0].price, prices[0]);

            assert_eq!(book.snapshot(), vec![(maker_side, prices[1], 2, 7)]);

            book.assert_invariants();
        }
    }

    #[test]
    fn test_modify_priority() {
        let mut book = OrderBook::new(2, 64, 128);
        let mut trades = Vec::with_capacity(2);

        book.add_limit_order(1, Side::Ask, 100, 10, &mut trades)
            .unwrap();

        book.add_limit_order(2, Side::Ask, 100, 10, &mut trades)
            .unwrap();

        book.modify_order(1, 100, 5, &mut trades).unwrap();

        assert_eq!(
            book.snapshot(),
            vec![(Side::Ask, 100, 1, 5), (Side::Ask, 100, 2, 10),]
        );

        let before = book.snapshot();

        assert_eq!(
            book.modify_order(1, 100, u64::MAX, &mut trades),
            Err(OrderError::QuantityOverflow)
        );

        assert_eq!(book.snapshot(), before);

        book.modify_order(1, 100, 8, &mut trades).unwrap();

        assert_eq!(
            book.snapshot(),
            vec![(Side::Ask, 100, 2, 10), (Side::Ask, 100, 1, 8),]
        );

        book.add_market_order(3, Side::Bid, 11, &mut trades)
            .unwrap();

        assert_eq!(trades[0].maker_id, 2);
        assert_eq!(trades[1].maker_id, 1);
        assert_eq!(book.best_ask(), Some((100, 7)));

        book.assert_invariants();
    }

    #[test]
    fn test_modify_crossing_atomicity() {
        let mut book = OrderBook::new(3, 64, 128);
        let mut trades = Vec::new();

        book.add_limit_order(1, Side::Bid, 99, 5, &mut trades)
            .unwrap();

        book.add_limit_order(2, Side::Ask, 100, 3, &mut trades)
            .unwrap();

        book.add_limit_order(3, Side::Ask, 101, 4, &mut trades)
            .unwrap();

        let before = book.snapshot();

        assert_eq!(
            book.modify_order(1, 101, 10, &mut trades),
            Err(OrderError::TradeBufferTooSmall)
        );

        assert_eq!(book.snapshot(), before);
        assert!(trades.is_empty());

        trades.reserve_exact(2);

        book.modify_order(1, 101, 10, &mut trades).unwrap();

        assert_eq!(trades.len(), 2);
        assert_eq!(trades[0].maker_id, 2);
        assert_eq!(trades[1].maker_id, 3);

        assert_eq!(book.snapshot(), vec![(Side::Bid, 101, 1, 3)]);

        book.assert_invariants();
    }

    #[test]
    fn test_fok_atomic_execution() {
        for side in [Side::Bid, Side::Ask] {
            let (maker_side, prices) = match side {
                Side::Bid => (Side::Ask, [1000, 66535]),
                Side::Ask => (Side::Bid, [66535, 1000]),
            };

            let mut book = OrderBook::new(2, 1000, 65536);
            let mut trades = Vec::new();

            book.add_limit_order(1, maker_side, prices[0], 5, &mut trades)
                .unwrap();

            book.add_limit_order(2, maker_side, prices[1], 7, &mut trades)
                .unwrap();

            let before = book.snapshot();

            assert_eq!(
                book.add_fok_order(3, side, prices[0], 12, &mut trades,),
                Err(OrderError::InsufficientLiquidity)
            );

            assert_eq!(
                book.add_fok_order(3, side, prices[1], 13, &mut trades,),
                Err(OrderError::InsufficientLiquidity)
            );

            assert_eq!(
                book.add_fok_order(3, side, prices[1], 12, &mut trades,),
                Err(OrderError::TradeBufferTooSmall)
            );

            assert_eq!(book.snapshot(), before);
            assert!(trades.is_empty());

            trades.reserve_exact(2);

            book.add_fok_order(3, side, prices[1], 10, &mut trades)
                .unwrap();

            assert_eq!(trades.len(), 2);
            assert_eq!(trades[0].maker_id, 1);
            assert_eq!(trades[0].qty, 5);
            assert_eq!(trades[1].maker_id, 2);
            assert_eq!(trades[1].qty, 5);

            assert_eq!(book.snapshot(), vec![(maker_side, prices[1], 2, 2)]);

            book.assert_invariants();

            trades.clear();

            book.add_fok_order(4, side, prices[1], 2, &mut trades)
                .unwrap();

            assert!(book.snapshot().is_empty());
            book.assert_invariants();
        }
    }

    #[test]
    fn test_post_only_order() {
        for side in [Side::Bid, Side::Ask] {
            let (maker_side, passive_price) = match side {
                Side::Bid => (Side::Ask, 99),
                Side::Ask => (Side::Bid, 101),
            };

            let mut book = OrderBook::new(2, 64, 128);
            let mut trades = Vec::new();

            book.add_limit_order(1, maker_side, 100, 5, &mut trades)
                .unwrap();

            let before = book.snapshot();

            assert_eq!(
                book.add_post_only_order(2, side, 100, 10),
                Err(OrderError::WouldCross)
            );

            assert_eq!(book.snapshot(), before);

            book.add_post_only_order(2, side, passive_price, 10)
                .unwrap();

            assert_eq!(
                book.add_post_only_order(3, side, passive_price, 5,),
                Err(OrderError::CapacityExceeded)
            );

            assert!(trades.is_empty());
            assert_eq!(book.snapshot().len(), 2);
            book.assert_invariants();
        }
    }
}
