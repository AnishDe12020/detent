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
}

impl BookSide {
    pub fn new(side: Side, base_price: Price, num_ticks: usize) -> Self {
        assert!(num_ticks > 0);
        assert!(
            base_price.checked_add((num_ticks - 1) as Price).is_some(),
            "price range overflow"
        );
        let num_words = num_ticks.div_ceil(64);

        let mut levels = Vec::with_capacity(num_ticks);
        levels.resize_with(num_ticks, PriceLevel::new);

        Self {
            side,
            base_price,
            levels,
            bitmap: vec![0u64; num_words],
            best_idx: None,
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
            self.bitmap[idx >> 6] |= 1u64 << (idx & 63);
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
        self.bitmap[idx >> 6] &= !(1u64 << (idx & 63));
        if self.best_idx == Some(idx) {
            self.best_idx = match self.side {
                Side::Ask => self.find_next_ask(idx >> 6),
                Side::Bid => self.find_next_bid(idx >> 6),
            }
        }
    }

    #[inline]
    fn find_next_ask(&self, start_word: usize) -> Option<usize> {
        for w in start_word..self.bitmap.len() {
            let word = self.bitmap[w];
            if word != 0 {
                return Some((w << 6) + word.trailing_zeros() as usize);
            }
        }
        None
    }

    #[inline]
    fn find_next_bid(&self, start_word: usize) -> Option<usize> {
        for w in (0..=start_word).rev() {
            let word = self.bitmap[w];
            if word != 0 {
                return Some((w << 6) + (63 - word.leading_zeros() as usize));
            }
        }
        None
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
    }
}
