use crate::types::{NULL_IDX, OrderId, SlabIdx};

#[derive(Clone, Copy)]
struct Slot {
    id: OrderId,
    idx: SlabIdx,
}

impl Slot {
    const EMPTY: Self = Self {
        id: 0,
        idx: NULL_IDX,
    };

    #[inline(always)]
    fn is_empty(self) -> bool {
        self.idx == NULL_IDX
    }
}

pub struct OrderIndex {
    slots: Vec<Slot>,
    mask: usize,
    len: usize,
    max_orders: usize,
}

impl OrderIndex {
    pub fn new(max_orders: usize) -> Self {
        let capacity = max_orders
            .checked_mul(2)
            .and_then(|n| n.max(2).checked_next_power_of_two())
            .expect("index capacity overflow");

        let capacity = std::env::var("DETENT_INDEX_BUCKETS")
            .ok()
            .map(|s| s.parse::<usize>().unwrap())
            .unwrap_or(capacity);

        assert!(capacity.is_power_of_two());
        assert!(capacity > max_orders);

        Self {
            slots: vec![Slot::EMPTY; capacity],
            mask: capacity - 1,
            len: 0,
            max_orders,
        }
    }

    #[inline(always)]
    fn home(&self, id: OrderId) -> usize {
        // SplitMix64 finalizer.
        let mut x = id;

        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^= x >> 31;

        x as usize & self.mask
    }

    #[inline(always)]
    fn find_slot(&self, id: OrderId) -> usize {
        let mut pos = self.home(id);

        loop {
            let slot = self.slots[pos];

            if slot.is_empty() || slot.id == id {
                return pos;
            }

            pos = (pos + 1) & self.mask;
        }
    }

    #[inline]
    pub fn get(&self, id: &OrderId) -> Option<&SlabIdx> {
        let pos = self.find_slot(*id);
        let slot = &self.slots[pos];

        if slot.is_empty() {
            None
        } else {
            Some(&slot.idx)
        }
    }

    #[inline]
    pub fn contains_key(&self, id: &OrderId) -> bool {
        self.get(id).is_some()
    }

    #[inline]
    pub fn insert(&mut self, id: OrderId, idx: SlabIdx) {
        assert!(self.len < self.max_orders);
        assert_ne!(idx, NULL_IDX);

        let pos = self.find_slot(id);

        assert!(self.slots[pos].is_empty(), "duplicate order ID");

        self.slots[pos] = Slot { id, idx };
        self.len += 1;
    }

    #[inline]
    pub fn remove(&mut self, id: &OrderId) -> Option<SlabIdx> {
        let pos = self.find_slot(*id);
        let removed = self.slots[pos];

        if removed.is_empty() {
            return None;
        }

        let mut hole = pos;
        let mut scan = (hole + 1) & self.mask;

        while !self.slots[scan].is_empty() {
            let entry = self.slots[scan];
            let home = self.home(entry.id);

            let probe_distance = scan.wrapping_sub(home) & self.mask;

            let hole_distance = scan.wrapping_sub(hole) & self.mask;

            if probe_distance >= hole_distance {
                self.slots[hole] = entry;
                hole = scan;
            }

            scan = (scan + 1) & self.mask;
        }

        self.slots[hole] = Slot::EMPTY;
        self.len -= 1;

        Some(removed.idx)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collision_deletion_wraparound() {
        let mut index = OrderIndex::new(4);

        let ids: Vec<_> = (0u64..)
            .filter(|&id| index.home(id) == index.mask)
            .take(3)
            .collect();

        for (i, &id) in ids.iter().enumerate() {
            index.insert(id, i as SlabIdx);
        }

        assert_eq!(index.remove(&ids[0]), Some(0));
        assert_eq!(index.get(&ids[1]), Some(&1));
        assert_eq!(index.get(&ids[2]), Some(&2));

        assert_eq!(index.remove(&ids[1]), Some(1));
        assert_eq!(index.remove(&ids[2]), Some(2));
        assert_eq!(index.len(), 0);

        index.insert(0, 0);
        index.insert(u64::MAX, 1);

        assert_eq!(index.get(&0), Some(&0));
        assert_eq!(index.get(&u64::MAX), Some(&1));
    }
}
