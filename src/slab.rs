use crate::types::{NULL_IDX, Order, SlabIdx};

pub struct OrderSlab {
    entries: Vec<Order>,
    free_list: Vec<SlabIdx>,
    max_orders: usize,
}

impl OrderSlab {
    pub fn with_capacity(cap: usize) -> Self {
        assert!(cap <= NULL_IDX as usize, "capacity exceeds max slab size");

        Self {
            entries: Vec::with_capacity(cap),
            free_list: Vec::with_capacity(cap),
            max_orders: cap,
        }
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.free_list.is_empty() && self.entries.len() >= self.max_orders
    }

    #[inline(always)]
    pub fn insert(&mut self, order: Order) -> SlabIdx {
        if let Some(idx) = self.free_list.pop() {
            self.entries[idx as usize] = order;
            idx
        } else {
            assert!(self.entries.len() < self.max_orders, "slab is full");

            let idx = self.entries.len() as SlabIdx;
            self.entries.push(order);
            idx
        }
    }

    #[inline(always)]
    pub fn remove(&mut self, idx: SlabIdx) {
        self.free_list.push(idx);
    }

    #[inline(always)]
    pub fn get(&self, idx: SlabIdx) -> &Order {
        &self.entries[idx as usize]
    }

    #[inline(always)]
    pub fn get_mut(&mut self, idx: SlabIdx) -> &mut Order {
        &mut self.entries[idx as usize]
    }
}
