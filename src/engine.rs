use crate::{
    book::{OrderBook, OrderError, Trade},
    types::{OrderId, Price, Qty, Side},
};

#[cfg(all(test, not(feature = "loom")))]
mod tests;

#[derive(Clone, Copy, Debug)]
pub enum Command {
    Limit(OrderId, Side, Price, Qty),
    Market(OrderId, Side, Qty),
    Ioc(OrderId, Side, Price, Qty),
    Fok(OrderId, Side, Price, Qty),
    PostOnly(OrderId, Side, Price, Qty),
    Modify(OrderId, Price, Qty),
    Cancel(OrderId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Applied,
    Remainder(Qty),
    Cancelled(bool),
    Rejected(OrderError),
}

impl Command {
    pub fn fields(self) -> [u64; 5] {
        let (kind, id, side, price, qty) = match self {
            Self::Limit(id, s, p, q) => (0, id, s, p, q),
            Self::Market(id, s, q) => (1, id, s, 0, q),
            Self::Ioc(id, s, p, q) => (2, id, s, p, q),
            Self::Fok(id, s, p, q) => (3, id, s, p, q),
            Self::PostOnly(id, s, p, q) => (4, id, s, p, q),
            Self::Modify(id, p, q) => (5, id, Side::Bid, p, q),
            Self::Cancel(id) => (6, id, Side::Bid, 0, 0),
        };
        [kind, id, u64::from(side == Side::Bid), price, qty]
    }
}

fn applied(r: Result<(), OrderError>) -> Outcome {
    match r {
        Ok(()) => Outcome::Applied,
        Err(e) => Outcome::Rejected(e),
    }
}
fn remainder(r: Result<Qty, OrderError>) -> Outcome {
    match r {
        Ok(q) => Outcome::Remainder(q),
        Err(e) => Outcome::Rejected(e),
    }
}

// Does NOT clear the output: append semantics are part of the contract.
#[inline]
pub fn dispatch(book: &mut OrderBook, trades: &mut Vec<Trade>, cmd: Command) -> Outcome {
    match cmd {
        Command::Limit(id, s, p, q) => applied(book.add_limit_order(id, s, p, q, trades)),
        Command::Market(id, s, q) => remainder(book.add_market_order(id, s, q, trades)),
        Command::Ioc(id, s, p, q) => remainder(book.add_ioc_order(id, s, p, q, trades)),
        Command::Fok(id, s, p, q) => applied(book.add_fok_order(id, s, p, q, trades)),
        Command::PostOnly(id, s, p, q) => applied(book.add_post_only_order(id, s, p, q)),
        Command::Modify(id, p, q) => applied(book.modify_order(id, p, q, trades)),
        Command::Cancel(id) => Outcome::Cancelled(book.cancel_order(id)),
    }
}

use crate::spsc::{Consumer, Producer};
use std::hint::spin_loop;

pub enum Request {
    Execute(Command),
    Shutdown,
}

pub enum Event {
    Trade(Trade),
    Completed(Outcome),
    Stopped,
}

fn send<T>(tx: &mut Producer<T>, mut value: T) {
    loop {
        match tx.try_push(value) {
            Ok(()) => return,
            Err(v) => {
                value = v;
                spin_loop();
            }
        }
    }
}

fn recv<T>(rx: &mut Consumer<T>) -> T {
    loop {
        if let Some(value) = rx.try_pop() {
            return value;
        }
        spin_loop();
    }
}

pub fn run(
    book: &mut OrderBook,
    trades: &mut Vec<Trade>,
    mut ingress: Consumer<Request>,
    mut egress: Producer<Event>,
) {
    loop {
        match recv(&mut ingress) {
            Request::Execute(cmd) => {
                trades.clear();

                let outcome = dispatch(book, trades, cmd);

                for trade in trades.drain(..) {
                    send(&mut egress, Event::Trade(trade));
                }

                send(&mut egress, Event::Completed(outcome));
            }
            Request::Shutdown => {
                send(&mut egress, Event::Stopped);
                return;
            }
        }
    }
}
