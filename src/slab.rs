use crate::types::{NULL_IDX, Order, Side, SlabIdx};

pub struct OrderSlab {
    entries: Box<[Order]>,
    free_head: SlabIdx,
}

impl OrderSlab {
    pub fn with_capacity(cap: usize) -> Self {
        assert!(cap <= NULL_IDX as usize, "capacity exceeds max slab size");

        let mut entries = Vec::with_capacity(cap);

        for i in 0..cap {
            entries.push(Order {
                id: 0,
                price_idx: 0,
                qty: 0,
                side: Side::Bid,
                prev: i as SlabIdx,
                next: if i + 1 < cap {
                    (i + 1) as SlabIdx
                } else {
                    NULL_IDX
                },
            });
        }

        Self {
            entries: entries.into_boxed_slice(),
            free_head: if cap == 0 { NULL_IDX } else { 0 },
        }
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.free_head == NULL_IDX
    }

    #[inline(always)]
    pub fn insert(&mut self, order: Order) -> SlabIdx {
        let idx = self.free_head;
        assert_ne!(idx, NULL_IDX, "slab is full");

        debug_assert_eq!(order.prev, NULL_IDX);
        debug_assert_eq!(order.next, NULL_IDX);

        let slot = &mut self.entries[idx as usize];

        debug_assert_eq!(slot.prev, idx);

        self.free_head = slot.next;
        *slot = order;

        idx
    }

    #[inline(always)]
    pub fn remove(&mut self, idx: SlabIdx) {
        let slot = &mut self.entries[idx as usize];

        assert_ne!(slot.prev, idx, "double free");

        debug_assert_eq!(slot.prev, NULL_IDX);
        debug_assert_eq!(slot.next, NULL_IDX);

        slot.prev = idx;
        slot.next = self.free_head;

        self.free_head = idx;
    }

    #[inline(always)]
    pub fn get(&self, idx: SlabIdx) -> &Order {
        let slot = &self.entries[idx as usize];
        debug_assert_ne!(slot.prev, idx, "access to free slot");
        slot
    }

    #[inline(always)]
    pub fn get_mut(&mut self, idx: SlabIdx) -> &mut Order {
        let slot = &mut self.entries[idx as usize];
        debug_assert_ne!(slot.prev, idx, "access to free slot");
        slot
    }
}
