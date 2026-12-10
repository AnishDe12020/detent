use super::BookSide;
use crate::{
    book::PriceLevel,
    types::{Price, Side},
};

impl BookSide {
    pub(crate) fn iter_levels(&self) -> impl Iterator<Item = (Price, &PriceLevel)> {
        self.levels
            .iter()
            .enumerate()
            .map(move |(idx, level)| (self.idx_to_price(idx), level))
    }

    pub(crate) fn assert_bitmap_invariants(&self) {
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
