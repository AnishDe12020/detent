pub type OrderId = u64;
pub type Price = u64;
pub type Qty = u64;
pub(crate) type SlabIdx = u32;

pub(crate) const NULL_IDX: SlabIdx = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Bid,
    Ask,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Order {
    pub(crate) id: OrderId,
    pub(crate) price_idx: u32,
    pub(crate) qty: Qty,
    pub(crate) side: Side,
    pub(crate) prev: SlabIdx,
    pub(crate) next: SlabIdx,
}
const _: () = assert!(std::mem::size_of::<Order>() == 32);
