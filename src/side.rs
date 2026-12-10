use crate::{
    book::PriceLevel,
    slab::OrderSlab,
    types::{Price, Qty, Side, SlabIdx},
};

pub struct BookSide {
    side: Side,
    base_price: Price,
    levels: Vec<PriceLevel>,
    bitmap: Vec<u64>,
    best_idx: Option<usize>,
    summary: Vec<u64>,
    root: Vec<u64>,
}

impl BookSide {
    pub fn new(side: Side, base_price: Price, num_ticks: usize) -> Self {
        assert!(num_ticks > 0);
        assert!(
            base_price.checked_add((num_ticks - 1) as Price).is_some(),
            "price range overflow"
        );
        let num_words = num_ticks.div_ceil(64);
        let num_summary_words = num_words.div_ceil(64);
        let num_root_words = num_summary_words.div_ceil(64);

        let mut levels = Vec::with_capacity(num_ticks);
        levels.resize_with(num_ticks, PriceLevel::new);

        Self {
            side,
            base_price,
            levels,
            bitmap: vec![0u64; num_words],
            best_idx: None,
            summary: vec![0u64; num_summary_words],
            root: vec![0u64; num_root_words],
        }
    }

    #[inline]
    pub fn qty_at(&self, idx: usize) -> Qty {
        self.levels[idx].total_qty
    }

    #[inline]
    pub fn try_price_to_idx(&self, price: Price) -> Option<usize> {
        let offset = price.checked_sub(self.base_price)?;

        if offset >= self.levels.len() as Price {
            return None;
        }

        Some(offset as usize)
    }

    #[inline(always)]
    pub fn price_to_idx(&self, price: Price) -> usize {
        self.try_price_to_idx(price)
            .expect("price outside tick range")
    }

    #[inline(always)]
    fn idx_to_price(&self, idx: usize) -> Price {
        self.base_price + idx as Price
    }

    #[inline(always)]
    pub fn best(&self) -> Option<(Price, Qty)> {
        self.best_idx
            .map(|idx| (self.idx_to_price(idx), self.levels[idx].total_qty))
    }

    #[inline(always)]
    pub fn best_level_mut(&mut self) -> Option<(Price, &mut PriceLevel)> {
        let idx = self.best_idx?;
        let price = self.idx_to_price(idx);
        Some((price, &mut self.levels[idx]))
    }

    #[inline(always)]
    pub fn add_order(&mut self, price: Price, slab_idx: SlabIdx, slab: &mut OrderSlab) {
        let idx = self.price_to_idx(price);
        let level = &mut self.levels[idx];
        let was_empty = level.is_empty();

        level.push_back(slab_idx, slab);

        if was_empty {
            self.mark_occupied(idx);
            self.best_idx = Some(match (self.best_idx, self.side) {
                (None, _) => idx,
                (Some(best), Side::Bid) => best.max(idx),
                (Some(best), Side::Ask) => best.min(idx),
            })
        }
    }

    #[inline(always)]
    pub fn remove_order(&mut self, price: Price, slab_idx: SlabIdx, slab: &mut OrderSlab) {
        let idx = self.price_to_idx(price);
        let level = &mut self.levels[idx];
        level.unlink(slab_idx, slab);

        if level.is_empty() {
            self.clear_level(idx);
        }
    }

    #[inline(always)]
    pub fn pop_best_if_empty(&mut self) {
        if let Some(idx) = self.best_idx {
            if self.levels[idx].is_empty() {
                self.clear_level(idx);
            }
        }
    }

    #[inline(always)]
    fn clear_level(&mut self, idx: usize) {
        let w = idx >> 6;

        self.bitmap[w] &= !(1u64 << (idx & 63));

        if self.bitmap[w] == 0 {
            let s = w >> 6;

            self.summary[s] &= !(1u64 << (w & 63));

            if self.summary[s] == 0 {
                self.root[s >> 6] &= !(1u64 << (s & 63));
            }
        }

        if self.best_idx == Some(idx) {
            self.best_idx = self.find_best(w);
        }
    }

    #[inline(always)]
    fn best_bit(&self, word: u64) -> usize {
        debug_assert_ne!(word, 0);

        match self.side {
            Side::Ask => word.trailing_zeros() as usize,
            Side::Bid => 63 - word.leading_zeros() as usize,
        }
    }

    #[inline]
    fn find_best(&self, old_word: usize) -> Option<usize> {
        let word = self.bitmap[old_word];

        if word != 0 {
            return Some((old_word << 6) + self.best_bit(word));
        }

        let mut s = old_word >> 6;

        if self.summary[s] == 0 {
            let r = match self.side {
                Side::Ask => self.root.iter().position(|&w| w != 0),
                Side::Bid => self.root.iter().rposition(|&w| w != 0),
            }?;

            s = (r << 6) + self.best_bit(self.root[r]);
        }

        let w = (s << 6) + self.best_bit(self.summary[s]);

        Some((w << 6) + self.best_bit(self.bitmap[w]))
    }

    #[inline(always)]
    fn mark_occupied(&mut self, idx: usize) {
        let w = idx >> 6;
        let old = self.bitmap[w];

        self.bitmap[w] = old | (1u64 << (idx & 63));

        if old == 0 {
            let s = w >> 6;
            let old_summary = self.summary[s];

            self.summary[s] = old_summary | (1u64 << (w & 63));

            if old_summary == 0 {
                self.root[s >> 6] |= 1u64 << (s & 63);
            }
        }
    }

    #[inline]
    pub fn reduce_order_at(
        &mut self,
        price_idx: usize,
        slab_idx: SlabIdx,
        new_qty: Qty,
        slab: &mut OrderSlab,
    ) {
        let order = slab.get_mut(slab_idx);

        debug_assert!(new_qty > 0);
        debug_assert!(new_qty < order.qty);

        let reduction = order.qty - new_qty;

        self.levels[price_idx].total_qty -= reduction;
        order.qty = new_qty;
    }

    pub fn can_fill_at(&self, limit_idx: usize, mut qty: Qty) -> bool {
        if qty == 0 {
            return true;
        }

        for offset in 0..self.root.len() {
            let r = match self.side {
                Side::Ask => offset,
                Side::Bid => self.root.len() - 1 - offset,
            };

            let mut summaries = self.root[r];

            while summaries != 0 {
                let bit = self.best_bit(summaries);
                summaries &= !(1u64 << bit);

                let s = (r << 6) + bit;
                let mut words = self.summary[s];

                while words != 0 {
                    let bit = self.best_bit(words);

                    words &= !(1u64 << bit);

                    let w = (s << 6) + bit;

                    let mut occupied = self.bitmap[w];

                    while occupied != 0 {
                        let bit = self.best_bit(occupied);

                        occupied &= !(1u64 << bit);

                        let idx = (w << 6) + bit;

                        let within_limit = match self.side {
                            Side::Ask => idx <= limit_idx,

                            Side::Bid => idx >= limit_idx,
                        };

                        if !within_limit {
                            return false;
                        }

                        qty = qty.saturating_sub(self.levels[idx].total_qty);

                        if qty == 0 {
                            return true;
                        }
                    }
                }
            }
        }

        false
    }
}

#[cfg(test)]
impl BookSide {
    pub fn iter_levels(&self) -> impl Iterator<Item = (Price, &PriceLevel)> {
        self.levels
            .iter()
            .enumerate()
            .map(move |(idx, level)| (self.idx_to_price(idx), level))
    }

    pub fn assert_bitmap_invariants(&self) {
        let mut expected_best = None;

        for (idx, level) in self.levels.iter().enumerate() {
            let occupied = !level.is_empty();

            let bit_set = self.bitmap[idx >> 6] & (1u64 << (idx & 63)) != 0;

            assert_eq!(occupied, bit_set, "bitmap mismatch at {idx}");

            if occupied && (expected_best.is_none() || self.side == Side::Bid) {
                expected_best = Some(idx);
            }
        }

        assert_eq!(self.best_idx, expected_best);

        let remainder = self.levels.len() & 63;
        if remainder != 0 {
            assert_eq!(self.bitmap.last().unwrap() >> remainder, 0);
        }

        for (i, words) in self.bitmap.chunks(64).enumerate() {
            let expected = words.iter().enumerate().fold(0u64, |acc, (bit, &word)| {
                acc | (u64::from(word != 0) << bit)
            });

            assert_eq!(self.summary[i], expected);
        }

        for (i, words) in self.summary.chunks(64).enumerate() {
            let expected = words.iter().enumerate().fold(0u64, |acc, (bit, &word)| {
                acc | (u64::from(word != 0) << bit)
            });

            assert_eq!(self.root[i], expected);
        }
    }
}
