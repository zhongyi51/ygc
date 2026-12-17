// Optional, separate Linux x86-64 profiling run. The second clock is
// bracketed by the wall timer and only counts the application thread.

#[repr(C)]
struct TimeSpec {
    seconds: i64,
    nanos: i64,
}

fn thread_ns() -> u64 {
    unsafe extern "C" {
        fn clock_gettime(clock: i32, result: *mut TimeSpec) -> i32;
    }
    let mut time = TimeSpec {
        seconds: 0,
        nanos: 0,
    };
    // SAFETY: the benchmark checks the Linux x86-64 ABI before building.
    // time is a writable struct timespec. CLOCK_THREAD_CPUTIME_ID is 3.
    assert_eq!(unsafe { clock_gettime(3, &mut time) }, 0);
    time.seconds as u64 * 1_000_000_000 + time.nanos as u64
}

// Summarize owner-only deferred destruction. No extra clocks are read
// on the previous version or on the unmodified formal probe builds.
thread_local! {
    static SWEEP_PHASES: Cell<[u64; 6]> = const { Cell::new([0; 6]) };
}

fn measure_sweep(phase: usize, start: Instant, units: usize) {
    let ns = start.elapsed().as_nanos() as u64;
    let mut counters = SWEEP_PHASES.get();
    counters[phase] += ns;
    counters[phase + 3] += units as u64;
    SWEEP_PHASES.set(counters);
}
