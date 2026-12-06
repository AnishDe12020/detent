use crate::types::{Order, SlabIdx};

pub struct OrderSlab {
    entries: Vec<Order>,
    free_list: Vec<SlabIdx>,
}

impl OrderSlab {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
            free_list: Vec::with_capacity(cap),
        }
    }

    #[inline(always)]
    pub fn insert(&mut self, order: Order) -> SlabIdx {
        if let Some(idx) = self.free_list.pop() {
            self.entries[idx as usize] = order;
            idx
        } else {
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
