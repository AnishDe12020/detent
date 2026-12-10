// Proptest regression seeds for this file: proptest-regressions/book/tests.txt

use super::*;
use crate::types::Side;
use proptest::prelude::*;

use crate::testing::support::{
    fuzz,
    model::{Command, Model, Outcome},
};

// unit tests

#[test]
fn test_resting_orders_update_bbo() {
    let mut book = OrderBook::new(16, 64, 128);
    let mut trades = Vec::with_capacity(512);

    book.add_limit_order(1, Side::Bid, 100, 10, &mut trades)
        .unwrap();
    book.add_limit_order(2, Side::Bid, 101, 5, &mut trades)
        .unwrap();
    book.add_limit_order(3, Side::Ask, 105, 8, &mut trades)
        .unwrap();
    book.add_limit_order(4, Side::Ask, 104, 12, &mut trades)
        .unwrap();

    assert!(trades.is_empty());
    assert_eq!(book.best_bid(), Some((101, 5)));
    assert_eq!(book.best_ask(), Some((104, 12)));
}

#[test]
fn test_fifo_matching_and_partial_fill() {
    let mut book = OrderBook::new(16, 64, 128);
    let mut trades = Vec::with_capacity(512);

    // FIFO so order 1 should fill before order 2
    book.add_limit_order(1, Side::Ask, 100, 10, &mut trades)
        .unwrap();
    book.add_limit_order(2, Side::Ask, 100, 15, &mut trades)
        .unwrap();

    // fills #1 fully and #2 partially
    book.add_limit_order(3, Side::Bid, 101, 18, &mut trades)
        .unwrap();

    assert_eq!(
        trades,
        vec![
            Trade {
                maker_id: 1,
                taker_id: 3,
                price: 100,
                qty: 10
            },
            Trade {
                maker_id: 2,
                taker_id: 3,
                price: 100,
                qty: 8
            },
        ]
    );
    assert_eq!(book.best_ask(), Some((100, 7)));
    assert_eq!(book.best_bid(), None);
}

#[test]
fn test_mid_queue_cancel_and_cleanup() {
    let mut book = OrderBook::new(16, 64, 128);
    let mut trades = Vec::with_capacity(512);

    book.add_limit_order(1, Side::Bid, 100, 10, &mut trades)
        .unwrap();
    book.add_limit_order(2, Side::Bid, 100, 20, &mut trades)
        .unwrap();
    book.add_limit_order(3, Side::Bid, 100, 30, &mut trades)
        .unwrap();

    assert!(book.cancel_order(2));
    assert!(!book.cancel_order(2));
    assert_eq!(book.best_bid(), Some((100, 40)));

    // should fill #1 fully and #3 partially as #2 is deleted
    book.add_limit_order(4, Side::Ask, 100, 25, &mut trades)
        .unwrap();
    assert_eq!(
        trades,
        vec![
            Trade {
                maker_id: 1,
                taker_id: 4,
                price: 100,
                qty: 10
            },
            Trade {
                maker_id: 3,
                taker_id: 4,
                price: 100,
                qty: 15
            },
        ]
    );
    assert_eq!(book.best_bid(), Some((100, 15)));
}

// invariant fuzzing

#[derive(Debug, Clone)]
enum Action {
    Add {
        is_bid: bool,
        price: Price,
        qty: Qty,
    },
    Cancel {
        order_id_offset: usize,
    },
}

fn action_strategy() -> impl Strategy<Value = Action> {
    let prices = prop_oneof![
        3 => 95u64..=105u64,
        2 => 64u64..=320u64,
        1 => prop::sample::select(vec![
            64u64, 127, 128, 191, 192,
            255, 256, 319, 320,
        ]),
    ];

    prop_oneof![
        3 => (any::<bool>(), prices, 1u64..=50u64)
            .prop_map(|(is_bid, price, qty)| Action::Add {
                is_bid,
                price,
                qty,
            }),
        1 => (0usize..200usize)
            .prop_map(|order_id_offset| Action::Cancel {
                order_id_offset,
            }),
    ]
}

proptest! {
    #[test]
    fn fuzz_order_book_invariants(actions in prop::collection::vec(action_strategy(), 1..300)) {
        let mut book = OrderBook::new(512, 64, 257);
        let mut trades = Vec::with_capacity(512);
        let mut next_id: OrderId = 1;

        for action in actions {
            trades.clear();
            match action {
                Action::Add { is_bid, price, qty } => {
                    let side = if is_bid { Side::Bid } else { Side::Ask };
                    book.add_limit_order(next_id, side, price, qty, &mut trades).unwrap();
                    next_id += 1;
                }
                Action::Cancel { order_id_offset } => {
                    if next_id > 1 {
                        let target = (order_id_offset as u64 % (next_id - 1)) + 1;
                        book.cancel_order(target);
                    }
                }
            }
            book.assert_invariants();
        }
    }

    #[test]
    fn fuzz_differential(
        actions in prop::collection::vec(action_strategy(), 1..300)
    ) {
        let mut book = OrderBook::new(512, 64, 257);
        let mut reference = Model::new(512, 64, 257);

        let mut trades = Vec::with_capacity(512);
        let mut ref_trades = Vec::new();
        let mut next_id: OrderId = 1;

        for action in actions {
            trades.clear();
            ref_trades.clear();

            match action {
                Action::Add { is_bid, price, qty } => {
                    let side = if is_bid {
                        Side::Bid
                    } else {
                        Side::Ask
                    };

                    book.add_limit_order(
                        next_id, side, price, qty, &mut trades
                    ).unwrap();

                    prop_assert_eq!(
                        reference.apply(
                            Command::Limit(next_id, side, price, qty),
                            trades.capacity(),
                            &mut ref_trades,
                        ),
                        Outcome::Applied
                    );

                    next_id += 1;
                }

                Action::Cancel { order_id_offset } => {
                    if next_id > 1 {
                        let target =
                            (order_id_offset as u64 % (next_id - 1)) + 1;

                        prop_assert_eq!(
                            Outcome::Cancelled(book.cancel_order(target)),
                            reference.apply(
                                Command::Cancel(target),
                                trades.capacity(),
                                &mut ref_trades,
                            )
                        );
                    }
                }
            }

            prop_assert_eq!(trades.as_slice(), ref_trades.as_slice());

            prop_assert_eq!(
                (book.best_bid(), book.best_ask()),
                reference.bbo()
            );

            prop_assert_eq!(book.snapshot(), reference.snapshot());

            book.assert_invariants();
        }
    }
    #[test]
    fn fuzz_all_order_types(
        seed in any::<u64>(),
        cap in 0usize..=16,
        ticks in prop::sample::select(vec![
            1usize, 63, 64, 65, 128, 193, 257
        ]),
        base_mode in 0u8..3,
        output_slots in 0usize..=16,
    ) {

        let base = match base_mode {
            0 => 0,
            1 => 10_000,
            _ => u64::MAX - (ticks as u64 - 1),
        };

        fuzz::verify_random(
            seed,
            cap,
            base,
            ticks,
            output_slots,
            |book, model| {
                book.assert_invariants();
                assert_eq!(
                    book.snapshot(),
                    model.snapshot()
                );
            },
        )
    }
}

#[test]
fn test_bitmap_sparse_cancellation() {
    for side in [Side::Ask, Side::Bid] {
        let mut book = OrderBook::new(16, 1000, 193);
        let mut trades = Vec::with_capacity(512);

        // deliberately skip 1128-1191
        let prices = match side {
            Side::Ask => [1000, 1063, 1064, 1192],
            Side::Bid => [1192, 1064, 1063, 1000],
        };

        let best = |book: &OrderBook| match side {
            Side::Ask => book.best_ask(),
            Side::Bid => book.best_bid(),
        };

        for (i, &price) in prices.iter().enumerate().rev() {
            book.add_limit_order(i as OrderId + 1, side, price, 10, &mut trades)
                .unwrap();
            assert_eq!(best(&book), Some((price, 10)));
            book.assert_invariants();
        }

        for (i, &price) in prices.iter().enumerate() {
            assert_eq!(best(&book), Some((price, 10)));
            assert!(book.cancel_order(i as OrderId + 1));
            book.assert_invariants();
        }

        assert_eq!(best(&book), None);
        assert!(trades.is_empty());

        book.add_limit_order(99, side, 1064, 5, &mut trades)
            .unwrap();
        assert_eq!(best(&book), Some((1064, 5)));
        book.assert_invariants();
    }
}

#[test]
fn test_bitmap_multi_level_sweep() {
    for side in [Side::Ask, Side::Bid] {
        let mut book = OrderBook::new(16, 1000, 193);
        let mut trades = Vec::with_capacity(512);

        let (prices, taker_side) = match side {
            Side::Ask => ([1000, 1063, 1064, 1192], Side::Bid),
            Side::Bid => ([1192, 1064, 1063, 1000], Side::Ask),
        };

        for (i, &price) in prices.iter().enumerate() {
            book.add_limit_order(i as OrderId + 1, side, price, 10, &mut trades)
                .unwrap();
        }

        // one order to consume all
        book.add_limit_order(99, taker_side, prices[3], 40, &mut trades)
            .unwrap();

        assert_eq!(trades.len(), 4);

        for (i, trade) in trades.iter().enumerate() {
            assert_eq!(trade.maker_id, i as OrderId + 1);
            assert_eq!(trade.taker_id, 99);
            assert_eq!(trade.price, prices[i]);
            assert_eq!(trade.qty, 10);
        }

        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), None);
        book.assert_invariants();
    }
}

#[test]
fn test_rejection_atomicity() {
    let mut book = OrderBook::new(1, 64, 128);
    let mut trades = Vec::with_capacity(512);

    book.add_limit_order(1, Side::Ask, 100, u64::MAX, &mut trades)
        .unwrap();

    let before = book.snapshot();

    let cases = [
        (1, Side::Bid, 100, 10, OrderError::DuplicateId),
        (2, Side::Bid, 63, 10, OrderError::InvalidPrice),
        (2, Side::Bid, 192, 10, OrderError::InvalidPrice),
        (2, Side::Bid, 100, 0, OrderError::InvalidQuantity),
        (2, Side::Ask, 100, 1, OrderError::QuantityOverflow),
        (2, Side::Bid, 99, 10, OrderError::CapacityExceeded),
    ];

    for (id, side, price, qty, error) in cases {
        assert_eq!(
            book.add_limit_order(id, side, price, qty, &mut trades),
            Err(error)
        );

        assert_eq!(book.snapshot(), before);
        assert!(trades.is_empty());
        book.assert_invariants();
    }
}

#[test]
fn test_full_slab_crossing() {
    for maker_side in [Side::Ask, Side::Bid] {
        let taker_side = match maker_side {
            Side::Ask => Side::Bid,
            Side::Bid => Side::Ask,
        };

        let mut book = OrderBook::new(1, 64, 128);
        let mut trades = Vec::with_capacity(512);

        book.add_limit_order(1, maker_side, 100, 10, &mut trades)
            .unwrap();

        // partial fill, full slab
        book.add_limit_order(2, taker_side, 100, 5, &mut trades)
            .unwrap();

        book.assert_invariants();

        // slot becomes available
        book.add_limit_order(3, taker_side, 100, 5, &mut trades)
            .unwrap();

        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), None);

        book.add_limit_order(1, maker_side, 100, 10, &mut trades)
            .unwrap();

        // consume maker and reuse its slot
        book.add_limit_order(4, taker_side, 100, 15, &mut trades)
            .unwrap();

        assert_eq!(book.snapshot(), vec![(taker_side, 100, 4, 5)]);

        book.assert_invariants();
    }
}

#[test]
fn test_trade_output_capacity() {
    let mut book = OrderBook::new(4, 64, 128);
    let mut trades = Vec::new();

    book.add_limit_order(1, Side::Ask, 100, 1, &mut trades)
        .unwrap();

    book.add_limit_order(2, Side::Ask, 101, 1, &mut trades)
        .unwrap();

    let before = book.snapshot();

    assert_eq!(
        book.add_limit_order(3, Side::Bid, 101, 2, &mut trades),
        Err(OrderError::TradeBufferTooSmall)
    );

    assert_eq!(book.snapshot(), before);
    assert!(trades.is_empty());

    trades.reserve_exact(2);
    let capacity = trades.capacity();

    book.add_limit_order(3, Side::Bid, 101, 2, &mut trades)
        .unwrap();

    assert_eq!(trades.len(), 2);
    assert_eq!(trades[0].maker_id, 1);
    assert_eq!(trades[1].maker_id, 2);
    assert_eq!(trades.capacity(), capacity);
    assert_eq!(book.best_ask(), None);

    book.assert_invariants();
}

#[test]
fn test_market_order_sweep() {
    for side in [Side::Bid, Side::Ask] {
        let maker_side = match side {
            Side::Bid => Side::Ask,
            Side::Ask => Side::Bid,
        };

        let prices = match side {
            Side::Bid => [100, 101],
            Side::Ask => [101, 100],
        };

        let mut book = OrderBook::new(2, 64, 128);
        let mut trades = Vec::with_capacity(2);

        book.add_limit_order(1, maker_side, prices[0], 10, &mut trades)
            .unwrap();

        book.add_limit_order(2, maker_side, prices[1], 15, &mut trades)
            .unwrap();

        let remaining = book.add_market_order(3, side, 30, &mut trades).unwrap();

        assert_eq!(remaining, 5);
        assert_eq!(trades.len(), 2);

        assert_eq!(trades[0].maker_id, 1);
        assert_eq!(trades[0].price, prices[0]);
        assert_eq!(trades[0].qty, 10);

        assert_eq!(trades[1].maker_id, 2);
        assert_eq!(trades[1].price, prices[1]);
        assert_eq!(trades[1].qty, 15);

        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), None);

        book.assert_invariants();
    }
}

#[test]
fn test_ioc_order() {
    for side in [Side::Bid, Side::Ask] {
        let (maker_side, prices, passive_price) = match side {
            Side::Bid => (Side::Ask, [100, 101], 99),
            Side::Ask => (Side::Bid, [101, 100], 102),
        };

        let mut book = OrderBook::new(2, 64, 128);
        let mut trades = Vec::new();

        book.add_limit_order(1, maker_side, prices[0], 5, &mut trades)
            .unwrap();

        book.add_limit_order(2, maker_side, prices[1], 7, &mut trades)
            .unwrap();

        let before = book.snapshot();

        assert_eq!(
            book.add_ioc_order(3, side, passive_price, 10, &mut trades,),
            Ok(10)
        );

        assert_eq!(
            book.add_ioc_order(3, side, prices[0], 10, &mut trades,),
            Err(OrderError::TradeBufferTooSmall)
        );

        assert_eq!(book.snapshot(), before);
        assert!(trades.is_empty());

        trades.reserve_exact(2);

        assert_eq!(
            book.add_ioc_order(3, side, prices[0], 10, &mut trades,),
            Ok(5)
        );

        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].maker_id, 1);
        assert_eq!(trades[0].qty, 5);
        assert_eq!(trades[0].price, prices[0]);

        assert_eq!(book.snapshot(), vec![(maker_side, prices[1], 2, 7)]);

        book.assert_invariants();
    }
}

#[test]
fn test_modify_priority() {
    let mut book = OrderBook::new(2, 64, 128);
    let mut trades = Vec::with_capacity(2);

    book.add_limit_order(1, Side::Ask, 100, 10, &mut trades)
        .unwrap();

    book.add_limit_order(2, Side::Ask, 100, 10, &mut trades)
        .unwrap();

    book.modify_order(1, 100, 5, &mut trades).unwrap();

    assert_eq!(
        book.snapshot(),
        vec![(Side::Ask, 100, 1, 5), (Side::Ask, 100, 2, 10),]
    );

    let before = book.snapshot();

    assert_eq!(
        book.modify_order(1, 100, u64::MAX, &mut trades),
        Err(OrderError::QuantityOverflow)
    );

    assert_eq!(book.snapshot(), before);

    book.modify_order(1, 100, 8, &mut trades).unwrap();

    assert_eq!(
        book.snapshot(),
        vec![(Side::Ask, 100, 2, 10), (Side::Ask, 100, 1, 8),]
    );

    book.add_market_order(3, Side::Bid, 11, &mut trades)
        .unwrap();

    assert_eq!(trades[0].maker_id, 2);
    assert_eq!(trades[1].maker_id, 1);
    assert_eq!(book.best_ask(), Some((100, 7)));

    book.assert_invariants();
}

#[test]
fn test_modify_crossing_atomicity() {
    let mut book = OrderBook::new(3, 64, 128);
    let mut trades = Vec::new();

    book.add_limit_order(1, Side::Bid, 99, 5, &mut trades)
        .unwrap();

    book.add_limit_order(2, Side::Ask, 100, 3, &mut trades)
        .unwrap();

    book.add_limit_order(3, Side::Ask, 101, 4, &mut trades)
        .unwrap();

    let before = book.snapshot();

    assert_eq!(
        book.modify_order(1, 101, 10, &mut trades),
        Err(OrderError::TradeBufferTooSmall)
    );

    assert_eq!(book.snapshot(), before);
    assert!(trades.is_empty());

    trades.reserve_exact(2);

    book.modify_order(1, 101, 10, &mut trades).unwrap();

    assert_eq!(trades.len(), 2);
    assert_eq!(trades[0].maker_id, 2);
    assert_eq!(trades[1].maker_id, 3);

    assert_eq!(book.snapshot(), vec![(Side::Bid, 101, 1, 3)]);

    book.assert_invariants();
}

#[test]
fn test_fok_atomic_execution() {
    for side in [Side::Bid, Side::Ask] {
        let (maker_side, prices) = match side {
            Side::Bid => (Side::Ask, [1000, 66535]),
            Side::Ask => (Side::Bid, [66535, 1000]),
        };

        let mut book = OrderBook::new(2, 1000, 65536);
        let mut trades = Vec::new();

        book.add_limit_order(1, maker_side, prices[0], 5, &mut trades)
            .unwrap();

        book.add_limit_order(2, maker_side, prices[1], 7, &mut trades)
            .unwrap();

        let before = book.snapshot();

        assert_eq!(
            book.add_fok_order(3, side, prices[0], 12, &mut trades,),
            Err(OrderError::InsufficientLiquidity)
        );

        assert_eq!(
            book.add_fok_order(3, side, prices[1], 13, &mut trades,),
            Err(OrderError::InsufficientLiquidity)
        );

        assert_eq!(
            book.add_fok_order(3, side, prices[1], 12, &mut trades,),
            Err(OrderError::TradeBufferTooSmall)
        );

        assert_eq!(book.snapshot(), before);
        assert!(trades.is_empty());

        trades.reserve_exact(2);

        book.add_fok_order(3, side, prices[1], 10, &mut trades)
            .unwrap();

        assert_eq!(trades.len(), 2);
        assert_eq!(trades[0].maker_id, 1);
        assert_eq!(trades[0].qty, 5);
        assert_eq!(trades[1].maker_id, 2);
        assert_eq!(trades[1].qty, 5);

        assert_eq!(book.snapshot(), vec![(maker_side, prices[1], 2, 2)]);

        book.assert_invariants();

        trades.clear();

        book.add_fok_order(4, side, prices[1], 2, &mut trades)
            .unwrap();

        assert!(book.snapshot().is_empty());
        book.assert_invariants();
    }
}

#[test]
fn test_post_only_order() {
    for side in [Side::Bid, Side::Ask] {
        let (maker_side, passive_price) = match side {
            Side::Bid => (Side::Ask, 99),
            Side::Ask => (Side::Bid, 101),
        };

        let mut book = OrderBook::new(2, 64, 128);
        let mut trades = Vec::new();

        book.add_limit_order(1, maker_side, 100, 5, &mut trades)
            .unwrap();

        let before = book.snapshot();

        assert_eq!(
            book.add_post_only_order(2, side, 100, 10),
            Err(OrderError::WouldCross)
        );

        assert_eq!(book.snapshot(), before);

        book.add_post_only_order(2, side, passive_price, 10)
            .unwrap();

        assert_eq!(
            book.add_post_only_order(3, side, passive_price, 5,),
            Err(OrderError::CapacityExceeded)
        );

        assert!(trades.is_empty());
        assert_eq!(book.snapshot().len(), 2);
        book.assert_invariants();
    }
}
