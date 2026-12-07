use detent::{book::OrderBook, types::Side};
use hdrhistogram::Histogram;
use std::time::Instant;

fn main() {
    let mut book = OrderBook::new(200_000, 9_000, 2048);
    let mut trades = Vec::with_capacity(64);
    let mut hist = Histogram::<u64>::new(3).unwrap();

    // pre-fault slab and hashmap pages
    for id in 1..=100_000u64 {
        book.add_limit_order(id, Side::Bid, 9_000, 10, &mut trades)
            .unwrap();
    }
    for id in 1..=100_000u64 {
        book.cancel_order(id);
    }

    for id in 1..=5_000u64 {
        let side = if id % 2 == 0 { Side::Bid } else { Side::Ask };
        let price = if side == Side::Bid {
            9_990 - (id % 50)
        } else {
            10_010 + (id % 50)
        };
        book.add_limit_order(id, side, price, 10, &mut trades)
            .unwrap();
    }

    let mut max_ns = 0u64;
    let mut max_id = 0u64;

    for id in 5_001..=105_000u64 {
        let side = if id % 2 == 0 { Side::Bid } else { Side::Ask };
        let price = 9_985 + (id % 30); // tight band so orders trigger
        trades.clear();

        let t0 = Instant::now();
        book.add_limit_order(id, side, price, 10, &mut trades)
            .unwrap();
        let elapsed_ns = t0.elapsed().as_nanos() as u64;

        if elapsed_ns > max_ns {
            max_ns = elapsed_ns;
            max_id = id;
        }
        let _ = hist.record(elapsed_ns);
    }

    println!("p50  : {} ns", hist.value_at_quantile(0.50));
    println!("p99  : {} ns", hist.value_at_quantile(0.99));
    println!("p99.9: {} ns", hist.value_at_quantile(0.999));
    println!("max  : {} ns (at id {})", hist.max(), max_id);
}
