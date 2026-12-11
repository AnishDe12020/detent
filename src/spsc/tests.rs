use super::*;

#[test]
fn fifo_and_capacity() {
    let (mut tx, mut rx) = channel(2);

    assert_eq!(rx.try_pop(), None);

    assert_eq!(tx.try_push(10), Ok(()));
    assert_eq!(tx.try_push(20), Ok(()));
    assert_eq!(tx.try_push(30), Err(30));

    assert_eq!(rx.try_pop(), Some(10));
    assert_eq!(tx.try_push(30), Ok(()));

    assert_eq!(rx.try_pop(), Some(20));
    assert_eq!(rx.try_pop(), Some(30));
    assert_eq!(rx.try_pop(), None);
}

#[test]
fn counter_overflow() {
    let (mut tx, mut rx) = channel(2);

    tx.ring.head.store(usize::MAX, Ordering::Relaxed);
    tx.ring.tail.store(usize::MAX, Ordering::Relaxed);
    tx.cached_head = usize::MAX;
    rx.cached_tail = usize::MAX;

    assert_eq!(tx.try_push(10), Ok(()));
    assert_eq!(tx.try_push(20), Ok(()));
    assert_eq!(tx.try_push(30), Err(30));

    assert_eq!(rx.try_pop(), Some(10));
    assert_eq!(rx.try_pop(), Some(20));
    assert_eq!(rx.try_pop(), None);
}

#[test]
fn non_copy_payload() {
    let (mut tx, mut rx) = channel(2);

    tx.try_push(String::from("detent")).unwrap();

    assert_eq!(rx.try_pop().as_deref(), Some("detent"));
}

#[test]
fn concurrent_fifo() {
    use std::thread;

    let n = if cfg!(miri) { 32 } else { 250_000 };

    for capacity in [1, 2, 8, 1024] {
        let (mut tx, mut rx) = channel(capacity);

        let producer = thread::spawn(move || {
            for i in 0..n {
                let mut value = i;

                loop {
                    match tx.try_push(value) {
                        Ok(()) => break,
                        Err(v) => {
                            value = v;
                            thread::yield_now();
                        }
                    }
                }
            }
        });

        for expected in 0..n {
            loop {
                if let Some(value) = rx.try_pop() {
                    assert_eq!(value, expected);
                    break;
                }

                thread::yield_now();
            }
        }

        producer.join().unwrap();
        assert!(rx.try_pop().is_none());
    }
}

#[test]
fn payloads_dropped_exactly_once() {
    #[derive(Debug)]
    struct Probe {
        id: usize,
        counts: Arc<[AtomicUsize; 4]>,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            self.counts[self.id].fetch_add(1, Ordering::Relaxed);
        }
    }

    let counts = Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));

    let probe = |id| Probe {
        id,
        counts: Arc::clone(&counts),
    };

    let (mut tx, mut rx) = channel(2);

    tx.try_push(probe(0)).unwrap();
    tx.try_push(probe(1)).unwrap();

    drop(rx.try_pop().unwrap());

    tx.try_push(probe(2)).unwrap();

    let rejected = tx.try_push(probe(3)).unwrap_err();
    drop(rejected);

    assert_eq!(counts[0].load(Ordering::Relaxed), 1);
    assert_eq!(counts[1].load(Ordering::Relaxed), 0);
    assert_eq!(counts[2].load(Ordering::Relaxed), 0);
    assert_eq!(counts[3].load(Ordering::Relaxed), 1);

    drop(tx);
    drop(rx);

    for count in counts.iter() {
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}
