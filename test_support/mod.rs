//! Shared, independent correctness oracle and deterministic workloads.
//! Include from src/testing/mod.rs (tests only) and benches/workloads.rs.
//! The includer must have OrderBook, OrderError, Trade, OrderId, Price, Qty
//! and Side in scope.
//! No dependency on the engine's slab, index, bitmaps or matching helpers.
//! Changing generation logic, the RNG or any constant here changes the
//! trace fingerprints.
#![allow(dead_code)] // Each harness uses a different subset of the helpers.

use super::{OrderBook, OrderError, OrderId, Price, Qty, Side, Trade};

pub mod all_orders;
pub mod fuzz;
pub mod mixed;
pub mod model;

pub const CAP: usize = 16_384;
pub const BASE: Price = 10_000;
pub const TICKS: usize = 4096;
pub const EVENTS: usize = 32_768;
const LAST: Price = BASE + TICKS as u64 - 1;
const MID: Price = BASE + TICKS as u64 / 2;

type Quote = Option<(Price, Qty)>;
type Bbo = (Quote, Quote);

// Fixed PRNG: identical events across processes, engines and builds.
pub struct Rng(pub u64);
impl Rng {
    pub fn pick(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        (x ^ (x >> 31)) % n
    }
    fn side(&mut self) -> Side {
        if self.pick(2) == 0 {
            Side::Bid
        } else {
            Side::Ask
        }
    }
}

#[inline]
pub fn opposite(side: Side) -> Side {
    match side {
        Side::Bid => Side::Ask,
        Side::Ask => Side::Bid,
    }
}
