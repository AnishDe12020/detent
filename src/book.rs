use crate::{
    index::OrderIndex,
    side::BookSide,
    slab::OrderSlab,
    types::{NULL_IDX, Order, OrderId, Price, Qty, Side, SlabIdx},
};

#[cfg(test)]
mod invariants;
#[cfg(test)]
mod tests;

pub(crate) struct PriceLevel {
    head: SlabIdx,
    tail: SlabIdx,
    pub(crate) total_qty: Qty,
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
            self.rest_order(id, side, price_idx, qty);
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

        self.rest_order(id, side, price_idx, qty);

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

        let (side, old_price_idx, old_qty) = {
            let order = self.slab.get(idx);
            (order.side, order.price_idx as usize, order.qty)
        };

        let own_side = match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        };

        let price_idx = own_side
            .try_price_to_idx(new_price)
            .ok_or(OrderError::InvalidPrice)?;

        if price_idx == old_price_idx && new_qty <= old_qty {
            if new_qty < old_qty {
                own_side.reduce_order_at(price_idx, idx, new_qty, &mut self.slab);
            }

            return Ok(());
        }

        let mut target_qty = own_side.qty_at(price_idx);

        if price_idx == old_price_idx {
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
            self.rest_order(id, side, price_idx, new_qty);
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
                        ask_price,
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
                        bid_price,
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
        trade_price: Price,
        taker_id: OrderId,
        qty: &mut Qty,
        slab: &mut OrderSlab,
        index: &mut OrderIndex,
        trades: &mut Vec<Trade>,
    ) {
        while *qty > 0 && level.head != NULL_IDX {
            let resting_idx = level.head;

            let (maker_id, fill_qty, fully_filled) = {
                let resting = slab.get_mut(resting_idx);
                let fill = (*qty).min(resting.qty);
                resting.qty -= fill;
                (resting.id, fill, resting.qty == 0)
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
    fn rest_order(&mut self, id: OrderId, side: Side, price_idx: usize, qty: Qty) {
        let idx = self.slab.insert(Order {
            id,
            price_idx: price_idx as u32,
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

        book_side.add_order(price_idx, idx, &mut self.slab);
    }

    pub fn cancel_order(&mut self, id: OrderId) -> bool {
        let Some(idx) = self.index.remove(&id) else {
            return false;
        };

        let (side, price_idx) = {
            let order = self.slab.get(idx);
            (order.side, order.price_idx as usize)
        };

        let book_side = match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        };

        book_side.remove_order(price_idx, idx, &mut self.slab);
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
