use detent::spsc::{Consumer, Producer, channel};
use std::{
    hint::{black_box, spin_loop},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const WARMUP: u64 = 100_000;
const MESSAGES: u64 = 5_000_000;
const CAPACITIES: [usize; 4] = [1, 64, 1024, 65536];
const REPEATS: usize = 5;

#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
fn pin(_: usize) {
    panic!("This benchmark requires Linux");
}

#[inline]
fn push(tx: &mut Producer<u64>, value: u64) {
    while tx.try_push(value).is_err() {
        spin_loop();
    }
}

#[inline]
fn pop(rx: &mut Consumer<u64>) -> u64 {
    loop {
        if let Some(value) = rx.try_pop() {
            return value;
        }
        spin_loop();
    }
}

fn same_thread(capacity: usize) -> Duration {
    pin(2);

    let (mut tx, mut rx) = channel(capacity);

    for i in 0..WARMUP {
        push(&mut tx, black_box(i));
        assert_eq!(pop(&mut rx), i);
    }

    let start = Instant::now();

    for i in 0..MESSAGES {
        push(&mut tx, black_box(i));
        assert_eq!(black_box(pop(&mut rx)), i);
    }

    start.elapsed()
}

fn concurrent(capacity: usize, consumer_cpu: usize) -> Duration {
    pin(2);

    let (mut tx, mut rx) = channel(capacity);
    let start_flag = Arc::new(AtomicBool::new(false));
    let producer_flag = Arc::clone(&start_flag);

    let (ready_tx, ready_rx) = mpsc::sync_channel(0);

    pin(consumer_cpu);

    let producer = thread::spawn(move || {
        pin(2);
        ready_tx.send(()).unwrap();

        for i in 0..WARMUP {
            push(&mut tx, black_box(i));
        }

        while !producer_flag.load(Ordering::Acquire) {
            spin_loop();
        }

        for i in 0..MESSAGES {
            push(&mut tx, black_box(i));
        }
    });

    ready_rx.recv().unwrap();

    for i in 0..WARMUP {
        assert_eq!(pop(&mut rx), i);
    }

    let start = Instant::now();
    start_flag.store(true, Ordering::Release);

    for i in 0..MESSAGES {
        assert_eq!(black_box(pop(&mut rx)), i);
    }

    let elapsed = start.elapsed();

    producer.join().unwrap();
    elapsed
}

fn main() {
    if !cfg!(target_os = "linux") {
        eprintln!("SPSC benchmark requires Linux");
        return;
    }

    if std::env::args().any(|arg| arg == "--latency") {
        for _ in 0..3 {
            round_trip(10);
            round_trip(4);
        }
        return;
    }

    println!("mode,capacity,repeat,messages,elapsed_ns,msg_per_sec");

    let modes = ["same_thread", "smt", "cross_core"];

    for repeat in 0..REPEATS {
        for capacity in CAPACITIES {
            for offset in 0..modes.len() {
                let mode = modes[(offset + repeat) % modes.len()];

                let elapsed = match mode {
                    "same_thread" => same_thread(capacity),
                    "smt" => concurrent(capacity, 10),
                    "cross_core" => concurrent(capacity, 4),
                    _ => unreachable!(),
                };

                println!(
                    "{mode},{capacity},{repeat},{MESSAGES},{},{:.0}",
                    elapsed.as_nanos(),
                    MESSAGES as f64 / elapsed.as_secs_f64(),
                );
            }
        }
    }
}

fn round_trip(peer_cpu: usize) {
    pin(2);

    const N: usize = 1_000_000;

    let (mut tx, mut peer_rx) = channel(1);
    let (mut peer_tx, mut rx) = channel(1);

    let peer = thread::spawn(move || {
        pin(peer_cpu);

        for _ in 0..WARMUP + N as u64 {
            let value = pop(&mut peer_rx);
            push(&mut peer_tx, value);
        }
    });

    for i in 0..WARMUP {
        push(&mut tx, i);
        assert_eq!(pop(&mut rx), i);
    }

    let mut samples = Vec::with_capacity(N);

    for i in 0..N as u64 {
        let start = Instant::now();

        push(&mut tx, black_box(i));
        let value = pop(&mut rx);

        samples.push(start.elapsed().as_nanos());
        assert_eq!(value, i);
    }

    peer.join().unwrap();
    samples.sort_unstable();

    println!(
        "cpu=2->{peer_cpu}->2 p50={}ns p99={}ns p999={}ns max={}ns",
        samples[N / 2 - 1],
        samples[N * 99 / 100 - 1],
        samples[N * 999 / 1000 - 1],
        samples[N - 1],
    );
}
