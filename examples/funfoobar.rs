extern crate alloc_stdlib;
extern crate brotli;

use std::cell::Cell;
use std::error::Error;
use std::ffi::OsStr;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::{env, fs, io, mem, process};

use alloc_stdlib::heap_alloc::WrapBox;
use brotli::enc::backward_references::UnionHasher;
use brotli::enc::{
    compress_multi_no_threadpool, BrotliAlloc, BrotliEncoderMaxCompressedSizeMulti,
    BrotliEncoderParams, Owned, SendAlloc, StandardAlloc,
};
use brotli::Allocator;

const WORKERS: usize = 2;
const USAGE: &str = "funfoobar <file> <even-countdown> <odd-countdown>\n\
    Writes compressed data to stdout and the first winner to stderr. A zero countdown is disabled.";

thread_local! {
    static ALLOCATIONS_LEFT: Cell<Option<u64>> = Cell::new(None);
}

struct Race {
    start: Barrier,
    countdowns: [AtomicU64; WORKERS],
    announced: Mutex<bool>,
}

impl Race {
    fn tick(&self, worker: usize, previous: u64) {
        if previous > 1 {
            self.countdowns[worker].fetch_sub(1, Ordering::Relaxed);
            return;
        }

        // Decide the winner in the same critical section as the decrement to zero.
        let mut announced = self.announced.lock().unwrap();
        self.countdowns[worker].fetch_sub(1, Ordering::Relaxed);
        if !*announced {
            *announced = true;
            drop(announced);
            eprintln!("{}", if worker == 0 { "foo" } else { "Bar" });
        }
    }
}

struct RaceAllocator {
    worker: usize,
    race: Arc<Race>,
    inner: StandardAlloc,
}

impl<T: Clone + Default> Allocator<T> for RaceAllocator {
    type AllocatedMemory = WrapBox<T>;

    fn alloc_cell(&mut self, len: usize) -> Self::AllocatedMemory {
        if len == 0 || mem::size_of::<T>() == 0 {
            return self.inner.alloc_cell(len);
        }

        ALLOCATIONS_LEFT.with(|left| {
            // Each worker owns one countdown. Start both at their first allocation.
            let previous = left.get().unwrap_or_else(|| {
                self.race.start.wait();
                self.race.countdowns[self.worker].load(Ordering::Relaxed)
            });
            let memory = self.inner.alloc_cell(len);
            left.set(Some(previous.saturating_sub(1)));
            if previous != 0 {
                self.race.tick(self.worker, previous);
            }
            memory
        })
    }

    fn free_cell(&mut self, memory: Self::AllocatedMemory) {
        self.inner.free_cell(memory);
    }
}

impl BrotliAlloc for RaceAllocator {}

fn countdown(arg: &OsStr) -> Result<u64, Box<dyn Error>> {
    Ok(arg.to_str().ok_or("expected a u64 countdown")?.parse()?)
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (file, even, odd) = match args.as_slice() {
        [help] if help == "--help" || help == "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        [file, even, odd] => (file, countdown(even)?, countdown(odd)?),
        _ => return Err(USAGE.into()),
    };

    let input = fs::read(file)?;
    let mut output = vec![0; BrotliEncoderMaxCompressedSizeMulti(input.len(), WORKERS)];
    let mut input = Owned::new(WrapBox::from(input));
    let race = Arc::new(Race {
        start: Barrier::new(WORKERS),
        countdowns: [AtomicU64::new(even), AtomicU64::new(odd)],
        announced: Mutex::new(false),
    });
    let allocator = |worker| {
        SendAlloc::new(
            RaceAllocator {
                worker,
                race: Arc::clone(&race),
                inner: StandardAlloc::default(),
            },
            UnionHasher::Uninit,
        )
    };
    let written = compress_multi_no_threadpool(
        &BrotliEncoderParams::default(),
        &mut input,
        &mut output,
        &mut [allocator(0), allocator(1)],
    )
    .map_err(|error| format!("compression failed ({error:?})"))?;
    let stdout = io::stdout();
    let mut writer = stdout.lock();
    writer.write_all(&output[..written])?;
    writer.flush()?;
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        process::exit(1);
    }
}
