use super::*;
use std::{
    arch::asm,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    time::{Duration, Instant},
};

fn prepare(bursty: bool) -> (Fixture, OrderBook, Vec<Trade>) {
    let f = build_fixture(bursty);
    let (mut book, mut trades) = new_state();

    warm(&mut book, &mut trades);

    // verify correctness
    seed(&f, &mut book, &mut trades);
    replay::<true>(&f, &mut book, &mut trades);
    drain(&f, &mut book, &mut trades);

    (f, book, trades)
}

// -------- Hardware-counter profiling --------

pub fn profile(bursty: bool) {
    let (f, mut book, mut trades) = prepare(bursty);

    let dir = std::env::var("DETENT_PERF_DIR").unwrap();

    let mut ctl = OpenOptions::new()
        .write(true)
        .open(format!("{dir}/ctl"))
        .unwrap();

    let mut ack = BufReader::new(File::open(format!("{dir}/ack")).unwrap());

    let mut response = String::new();

    let mut control = |cmd: &str| {
        writeln!(ctl, "{cmd}").unwrap();

        response.clear();
        ack.read_line(&mut response).unwrap();

        assert_eq!(response.trim_matches('\0').trim(), "ack");
    };

    const ROUNDS: usize = 4096;

    control("enable");

    for _ in 0..ROUNDS {
        seed(&f, &mut book, &mut trades);
        replay::<false>(&f, &mut book, &mut trades);
        drain(&f, &mut book, &mut trades);
    }

    control("disable");

    println!(
        "profile: rounds={} replay_commands={} total_commands={}",
        ROUNDS,
        ROUNDS * EVENTS,
        ROUNDS * commands_per_round(&f),
    );
}

// -------- Timestamp counter --------

#[inline(always)]
fn timestamp() -> (u64, u32) {
    let lo: u32;
    let hi: u32;
    let aux: u32;

    unsafe {
        asm!(
            "rdtscp",
            "lfence",
            out("eax") lo,
            out("edx") hi,
            out("ecx") aux,
            options(nostack, preserves_flags),
        );
    }

    (((hi as u64) << 32) | lo as u64, aux)
}

fn calibrate_tsc() -> f64 {
    let mut rates = [0.0f64; 5];

    for rate in &mut rates {
        let wall = Instant::now();
        let (start, cpu) = timestamp();

        std::thread::sleep(Duration::from_millis(100));

        let (end, end_cpu) = timestamp();
        let elapsed = wall.elapsed().as_secs_f64();

        assert_eq!(cpu, end_cpu);

        *rate = (end - start) as f64 / elapsed;
    }

    rates.sort_by(f64::total_cmp);
    rates[2]
}

fn report(label: &str, samples: &mut [u64], hz: f64) {
    samples.sort_unstable();

    println!("{label}: n={}", samples.len());

    for (name, p) in [("p50", 0.50), ("p99", 0.99), ("p99.9", 0.999), ("max", 1.0)] {
        let rank = (samples.len() as f64 * p).ceil() as usize;
        let ticks = samples[rank.saturating_sub(1)];
        let ns = ticks as f64 * 1e9 / hz;

        println!("  {name}: {ticks} ticks / {ns:.2} ns");
    }
}

// -------- Per-command latency --------

pub fn tsc_tail() {
    let hz = calibrate_tsc();

    println!("TSC frequency: {:.6} GHz", hz / 1e9);

    let mut overhead = Vec::with_capacity(EVENTS);

    for _ in 0..EVENTS {
        let (start, cpu) = timestamp();
        let (end, end_cpu) = timestamp();

        assert_eq!(cpu, end_cpu);
        overhead.push(end - start);
    }

    report("timer overhead", &mut overhead, hz);

    const ROUNDS: usize = 32;

    for bursty in [false, true] {
        let (f, mut book, mut trades) = prepare(bursty);

        let mut samples = Vec::with_capacity(ROUNDS * EVENTS);

        for _ in 0..ROUNDS {
            seed(&f, &mut book, &mut trades);

            for &cmd in &f.events {
                trades.clear();

                let (start, cpu) = timestamp();

                let result = dispatch(&mut book, &mut trades, cmd);

                black_box(result);
                black_box(trades.as_slice());

                let (end, end_cpu) = timestamp();

                assert_eq!(cpu, end_cpu);
                samples.push(end - start);
            }

            drain(&f, &mut book, &mut trades);
        }

        report(if bursty { "bursty" } else { "steady" }, &mut samples, hz);
    }
}
