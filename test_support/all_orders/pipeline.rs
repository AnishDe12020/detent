use super::*;
use crate::{
    engine::{self, Event, Request},
    spsc::{Consumer, Producer, channel},
};
use std::{
    hint::{black_box, spin_loop},
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const QUEUE_CAP: usize = 1024;
const REPEATS: usize = 5;

fn pin(cpu: usize) {
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(cpu, &mut set);

        assert_eq!(
            libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set,),
            0,
            "affinity failed: {}",
            std::io::Error::last_os_error(),
        );
    }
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

fn direct(f: &Fixture) -> Duration {
    pin(4);

    let (mut book, mut trades) = new_state();
    warm(&mut book, &mut trades);
    seed(f, &mut book, &mut trades);

    let start = Instant::now();
    replay::<false>(f, &mut book, &mut trades);
    let elapsed = start.elapsed();

    drain(f, &mut book, &mut trades);

    elapsed
}

fn pipelined<const VERIFY: bool>(f: &Fixture) -> Duration {
    pin(6);

    let (mut tx, ingress) = channel(QUEUE_CAP);
    let (egress, mut rx) = channel(QUEUE_CAP);

    let ready = Barrier::new(3);
    let go = AtomicBool::new(false);

    thread::scope(|s| {
        let ready = &ready;
        let go = &go;

        let matcher = s.spawn(move || {
            pin(4);

            let (mut book, mut trades) = new_state();
            warm(&mut book, &mut trades);
            seed(f, &mut book, &mut trades);

            ready.wait();

            engine::run(&mut book, &mut trades, ingress, egress);

            (book, trades)
        });

        let sender = s.spawn(move || {
            pin(2);
            ready.wait();

            while !go.load(Ordering::Acquire) {
                spin_loop();
            }

            for &cmd in &f.events {
                send(&mut tx, Request::Execute(cmd));
            }

            send(&mut tx, Request::Shutdown);
        });

        ready.wait();

        let start = Instant::now();
        go.store(true, Ordering::Release);

        let mut total_fills = 0;

        for i in 0..f.events.len() {
            let mut fills = 0;

            loop {
                match recv(&mut rx) {
                    Event::Trade(trade) => {
                        if VERIFY {
                            assert_eq!(trade, f.expected[i].trades[fills],);
                        }

                        black_box(trade);
                        fills += 1;
                    }

                    Event::Completed(outcome) => {
                        if VERIFY {
                            assert_eq!(outcome, f.expected[i].outcome,);
                            assert_eq!(fills, f.expected[i].trades.len(),);
                        }

                        black_box(outcome);
                        break;
                    }

                    Event::Stopped => {
                        panic!("premature shutdown");
                    }
                }
            }

            total_fills += fills;
        }

        let elapsed = start.elapsed();

        assert_eq!(
            total_fills,
            f.expected.iter().map(|e| e.trades.len()).sum::<usize>(),
        );

        assert!(matches!(recv(&mut rx), Event::Stopped));

        sender.join().unwrap();

        let (mut book, mut trades) = matcher.join().unwrap();

        drain(f, &mut book, &mut trades);

        elapsed
    })
}

pub fn run() {
    if std::env::var_os("DETENT_PIPELINE_LATENCY").is_some() {
        for bursty in [false, true] {
            let label = if bursty { "bursty" } else { "steady" };
            let f = build_fixture(bursty);

            latency(&f);

            for repeat in 0..3 {
                let mut samples = latency(&f);
                samples.sort_unstable();

                let n = samples.len();
                let percentile = |p: usize| samples[(n * p).div_ceil(1000) - 1];

                println!(
                    "{label} repeat={repeat} p50={}ns p99={}ns p999={}ns max={}ns",
                    percentile(500),
                    percentile(990),
                    percentile(999),
                    samples[n - 1],
                );
            }
        }

        return;
    }

    println!("workload,mode,repeat,commands,elapsed_ns,commands_per_sec");

    for bursty in [false, true] {
        let label = if bursty { "bursty" } else { "steady" };
        let f = build_fixture(bursty);

        pipelined::<true>(&f);
        direct(&f);

        for repeat in 0..REPEATS {
            let modes = if repeat % 2 == 0 {
                ["direct", "pipeline"]
            } else {
                ["pipeline", "direct"]
            };

            for mode in modes {
                let elapsed = match mode {
                    "direct" => direct(&f),
                    "pipeline" => pipelined::<false>(&f),
                    _ => unreachable!(),
                };

                println!(
                    "{label},{mode},{repeat},{},{},{:.0}",
                    f.events.len(),
                    elapsed.as_nanos(),
                    f.events.len() as f64 / elapsed.as_secs_f64(),
                );
            }
        }
    }
}

fn latency(f: &Fixture) -> Vec<u128> {
    pin(2);

    let (mut tx, ingress) = channel(QUEUE_CAP);
    let (egress, mut rx) = channel(QUEUE_CAP);

    let ready = Barrier::new(2);
    let mut samples = Vec::with_capacity(f.events.len());

    thread::scope(|s| {
        let ready = &ready;

        let matcher = s.spawn(move || {
            pin(4);

            let (mut book, mut trades) = new_state();
            warm(&mut book, &mut trades);
            seed(f, &mut book, &mut trades);

            ready.wait();

            engine::run(&mut book, &mut trades, ingress, egress);

            (book, trades)
        });

        ready.wait();

        for (i, &cmd) in f.events.iter().enumerate() {
            let mut fills = 0;
            let start = Instant::now();

            send(&mut tx, Request::Execute(cmd));

            let outcome = loop {
                match recv(&mut rx) {
                    Event::Trade(trade) => {
                        black_box(trade);
                        fills += 1;
                    }
                    Event::Completed(outcome) => break outcome,
                    Event::Stopped => panic!("premature shutdown"),
                }
            };

            samples.push(start.elapsed().as_nanos());

            assert_eq!(outcome, f.expected[i].outcome);
            assert_eq!(fills, f.expected[i].trades.len());
        }

        send(&mut tx, Request::Shutdown);
        assert!(matches!(recv(&mut rx), Event::Stopped));

        let (mut book, mut trades) = matcher.join().unwrap();
        drain(f, &mut book, &mut trades);
    });

    samples
}
