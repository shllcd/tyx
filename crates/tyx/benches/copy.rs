use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use divan::{Bencher, black_box};
use tyx::{Encode, Writer};

struct Counting;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static REALLOCS: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

// SAFETY: every call forwards to `System` with the caller's layout unchanged; only counters are added.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Relaxed);
        // SAFETY: same contract as `GlobalAlloc::alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Relaxed);
        // SAFETY: same contract as `GlobalAlloc::alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as `GlobalAlloc::dealloc`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        REALLOCS.fetch_add(1, Relaxed);
        ALLOC_BYTES.fetch_add(new_size as u64, Relaxed);
        // SAFETY: same contract as `GlobalAlloc::realloc`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

#[derive(Debug, Clone, PartialEq, tyx::Type)]
struct Nested {
    name: String,
    data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, tyx::Type)]
struct Payload {
    label: String,
    blob: Vec<u8>,
    nested: Nested,
}

fn varint_len(value: u64) -> usize {
    (64 - (value | 1).leading_zeros() as usize).div_ceil(7)
}

fn prefixed_len(len: usize) -> usize {
    varint_len(len as u64) + len
}

fn encode_ideal(value: &Payload, w: &mut Writer) {
    let nested_body = prefixed_len(value.nested.name.len()) + prefixed_len(value.nested.data.len());
    let nested = prefixed_len(nested_body);
    let root_body = prefixed_len(value.label.len()) + prefixed_len(value.blob.len()) + nested;
    w.varint((root_body as u64) << 1);
    w.len_prefixed(value.label.as_bytes());
    w.len_prefixed(&value.blob);
    w.varint((nested_body as u64) << 1);
    w.len_prefixed(value.nested.name.as_bytes());
    w.len_prefixed(&value.nested.data);
}

fn sample() -> Payload {
    Payload {
        label: "l".repeat(1024),
        blob: (0..2048).map(|i| i as u8).collect(),
        nested: Nested { name: "n".repeat(512), data: (0..512).map(|i| i as u8).collect() },
    }
}

#[derive(Default)]
struct Stats {
    allocs: u64,
    reallocs: u64,
    bytes: u64,
}

fn measure<R>(f: impl FnOnce() -> R) -> (R, Stats) {
    let allocs = ALLOCS.load(Relaxed);
    let reallocs = REALLOCS.load(Relaxed);
    let bytes = ALLOC_BYTES.load(Relaxed);
    let result = f();
    (
        result,
        Stats {
            allocs: ALLOCS.load(Relaxed) - allocs,
            reallocs: REALLOCS.load(Relaxed) - reallocs,
            bytes: ALLOC_BYTES.load(Relaxed) - bytes,
        },
    )
}

fn print_allocations() {
    let value = sample();
    let encoded = tyx::to_vec(&value);
    println!("\nencoded {} B", encoded.len());

    let (_, stats) = measure(|| tyx::to_vec(black_box(&value)));
    println!("tyx::to_vec: {} allocs, {} reallocs, {} B requested", stats.allocs + stats.reallocs, stats.reallocs, stats.bytes);

    let mut buf = Vec::new();
    let (_, stats) = measure(|| {
        buf.clear();
        tyx::encode_into(black_box(&value), &mut buf);
    });
    println!(
        "tyx::encode_into (cold buffer): {} allocs, {} reallocs, {} B requested",
        stats.allocs + stats.reallocs,
        stats.reallocs,
        stats.bytes
    );

    let mut buf = tyx::to_vec(&value);
    let (_, stats) = measure(|| {
        buf.clear();
        tyx::encode_into(black_box(&value), &mut buf);
    });
    println!(
        "tyx::encode_into (warm buffer): {} allocs, {} reallocs, {} B requested",
        stats.allocs + stats.reallocs,
        stats.reallocs,
        stats.bytes
    );
    assert_eq!(buf, encoded);

    let mut ideal = Writer::with_capacity(encoded.len());
    encode_ideal(&value, &mut ideal);
    assert_eq!(ideal.as_slice(), encoded);
}

#[divan::bench]
fn copy_payload(bencher: Bencher) {
    let src = tyx::to_vec(&sample());
    let mut dst = Vec::with_capacity(src.len());
    bencher.bench_local(|| {
        dst.clear();
        dst.extend_from_slice(black_box(&src));
    });
}

#[divan::bench]
fn to_vec(bencher: Bencher) {
    let value = sample();
    bencher.bench_local(|| tyx::to_vec(black_box(&value)));
}

#[divan::bench]
fn pre_sized(bencher: Bencher) {
    let value = sample();
    let mut w = Writer::with_capacity(tyx::to_vec(&value).len());
    bencher.bench_local(|| {
        w.clear();
        value.encode(&mut w);
    });
}

#[divan::bench]
fn ideal_pre_sized(bencher: Bencher) {
    let value = sample();
    let mut w = Writer::with_capacity(tyx::to_vec(&value).len());
    bencher.bench_local(|| {
        w.clear();
        encode_ideal(&value, &mut w);
    });
}

#[divan::bench]
fn encode_into(bencher: Bencher) {
    let value = sample();
    let mut buf = Vec::new();
    bencher.bench_local(|| {
        buf.clear();
        tyx::encode_into(black_box(&value), &mut buf);
    });
}

fn main() {
    print_allocations();
    divan::main();
}
