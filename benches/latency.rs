use criterion::{Criterion, criterion_group, criterion_main};
use detent::{book::OrderBook, types::Side};
use std::hint::black_box;

fn bench_add_and_cancel(c: &mut Criterion) {
    let n = 10_000u64;
    let mut trades = Vec::with_capacity(64);

    c.bench_function("add_and_cancel_10k", |b| {
        b.iter(|| {
            let mut book = OrderBook::new(16_384, 10_000, 64);
            for id in 1..=n {
                let side = if id % 2 == 0 { Side::Bid } else { Side::Ask };
                let price = 10_000 + (id % 50);
                trades.clear();
                book.add_limit_order(id, side, price, 10, &mut trades);
            }
            for id in 1..=n {
                black_box(book.cancel_order(id));
            }
            black_box(&book);
        });
    });
}

criterion_group!(benches, bench_add_and_cancel);
criterion_main!(benches);
