use super::*;
use loom::thread;

fn check_fifo(capacity: usize) {
    loom::model(move || {
        let (mut tx, mut rx) = channel(capacity);

        let producer = thread::spawn(move || {
            assert_eq!(tx.try_push(10), Ok(()));
            tx.try_push(20)
        });

        let mut received = Vec::new();

        for _ in 0..2 {
            if let Some(value) = rx.try_pop() {
                received.push(value);
            }
        }

        let second = producer.join().unwrap();

        for _ in 0..2 {
            if let Some(value) = rx.try_pop() {
                received.push(value);
            }
        }

        match second {
            Ok(()) => assert_eq!(received, vec![10, 20]),
            Err(20) => assert_eq!(received, vec![10]),
            Err(_) => panic!("incorrect rejected payload"),
        }

        if capacity == 2 {
            assert_eq!(second, Ok(()));
        }

        assert_eq!(rx.try_pop(), None);
    });
}

#[test]
fn single_slot_reuse() {
    check_fifo(1);
}

#[test]
fn two_slot_fifo() {
    check_fifo(2);
}
