use super::OrderBook;
use crate::types::{NULL_IDX, OrderId, Price, Qty, Side};

impl OrderBook {
    pub(super) fn assert_invariants(&self) {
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
                    assert_eq!(
                        Some(order.price_idx as usize),
                        book_side.try_price_to_idx(price)
                    );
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

    pub(super) fn snapshot(&self) -> Vec<(Side, Price, OrderId, Qty)> {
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
