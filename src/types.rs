pub type OrderId = u64;
pub type Price = u64;
pub type Qty = u64;
pub type SlabIdx = u32;

pub const NULL_IDX: SlabIdx = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Bid,
    Ask,
}

#[derive(Debug, Clone, Copy)]
pub struct Order {
    pub id: OrderId,
    pub price: Price,
    pub qty: Qty,
    pub side: Side,
    pub prev: SlabIdx,
    pub next: SlabIdx,
}
