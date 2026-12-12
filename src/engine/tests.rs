use super::*;
use crate::spsc::channel;
use std::thread;

#[test]
fn pipeline_backpressure() {
    let commands = [
        Command::Limit(1, Side::Ask, 100, 2),
        Command::Limit(2, Side::Ask, 101, 3),
        Command::Market(3, Side::Bid, 5),
        Command::Fok(4, Side::Bid, 101, 1),
        Command::Cancel(1),
    ];

    let (mut input, ingress) = channel(1);
    let (egress, mut output) = channel(1);

    let matcher = thread::spawn(move || {
        let mut book = OrderBook::new(16, 100, 16);
        let mut trades = Vec::with_capacity(16);

        run(&mut book, &mut trades, ingress, egress);
    });

    let sender = thread::spawn(move || {
        for cmd in commands {
            send(&mut input, Request::Execute(cmd));
        }

        send(&mut input, Request::Shutdown);
    });

    let mut book = OrderBook::new(16, 100, 16);
    let mut trades = Vec::with_capacity(16);

    for (i, cmd) in commands.into_iter().enumerate() {
        trades.clear();
        let expected = dispatch(&mut book, &mut trades, cmd);

        if i == 2 {
            assert_eq!(trades.len(), 2);
        }

        for trade in &trades {
            match recv(&mut output) {
                Event::Trade(actual) => assert_eq!(&actual, trade),
                _ => panic!("expected trade"),
            }
        }

        match recv(&mut output) {
            Event::Completed(actual) => assert_eq!(actual, expected),
            _ => panic!("expected completion"),
        }
    }

    assert!(matches!(recv(&mut output), Event::Stopped));

    sender.join().unwrap();
    matcher.join().unwrap();

    assert!(output.try_pop().is_none());
}
