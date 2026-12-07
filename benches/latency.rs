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
                book.add_limit_order(id, side, price, 10, &mut trades)
                    .unwrap();
            }
            for id in 1..=n {
                black_box(book.cancel_order(id));
            }
            black_box(&book);
        });
    });
}

fn bench_deep_book(c: &mut Criterion) {
    use criterion::{BenchmarkId, Throughput};

    const N: u64 = 65_536;
    const BASE: u64 = 20_000;
    const BATCH: usize = 4096;

    let mut group = c.benchmark_group("deep_book");
    group.throughput(Throughput::Elements((BATCH * 2) as u64));

    for levels in [1usize, 64, 1024, 4096] {
        group.bench_with_input(
            BenchmarkId::from_parameter(levels),
            &levels,
            |b, &levels| {
                let mut book = OrderBook::new(131_072, BASE, 4096);
                let mut trades = Vec::with_capacity(64);

                for id in 1..=N {
                    let price = BASE + (id - 1) % levels as u64;

                    book.add_limit_order(id, Side::Ask, price, 10, &mut trades)
                        .unwrap();
                }

                let probes: Vec<_> = (0..BATCH)
                    .map(|i| {
                        let price = BASE + ((i * 4051) % levels) as u64;

                        (N + 1 + i as u64, price)
                    })
                    .collect();

                b.iter(|| {
                    for &(id, price) in &probes {
                        book.add_limit_order(id, Side::Ask, price, 1, &mut trades)
                            .unwrap();

                        assert!(book.cancel_order(id));
                    }
                });

                assert!(trades.is_empty());
                assert_eq!(book.best_ask(), Some((BASE, N / levels as u64 * 10)));
            },
        );
    }

    group.finish();
}

criterion_group!(benches, bench_add_and_cancel, bench_deep_book);
criterion_main!(benches);
