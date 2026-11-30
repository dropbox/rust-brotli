extern crate brotli;

use std::any::type_name;
use std::fmt::Write;
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

use brotli::enc::singlethreading::SingleThreadedSpawner;
use brotli::enc::threading::CompressMultiSlice;
use brotli::enc::{
    compress_multi_no_threadpool, BrotliAlloc, BrotliCompressCustomAlloc,
    BrotliEncoderMaxCompressedSizeMulti, BrotliEncoderParams, Owned, SendAlloc, StandardAlloc,
    UnionHasher,
};
use brotli::{Allocator, Decompressor, SliceWrapper};

type Trace = Arc<Mutex<Vec<String>>>;

struct ExactAllocator(Trace);

impl<T: Clone + Default> Allocator<T> for ExactAllocator {
    type AllocatedMemory = <StandardAlloc as Allocator<T>>::AllocatedMemory;

    fn alloc_cell(&mut self, len: usize) -> Self::AllocatedMemory {
        let memory =
            <StandardAlloc as Allocator<T>>::alloc_cell(&mut StandardAlloc::default(), len);
        assert_eq!(memory.slice().len(), len);
        self.0
            .lock()
            .unwrap()
            .push(format!("+{}:{}", type_name::<T>(), len));
        memory
    }

    fn free_cell(&mut self, memory: Self::AllocatedMemory) {
        self.0
            .lock()
            .unwrap()
            .push(format!("-{}:{}", type_name::<T>(), memory.slice().len()));
        <StandardAlloc as Allocator<T>>::free_cell(&mut StandardAlloc::default(), memory);
    }
}

impl BrotliAlloc for ExactAllocator {}

struct Input(Vec<u8>);

impl SliceWrapper<u8> for Input {
    fn slice(&self) -> &[u8] {
        &self.0
    }
}

fn next_byte(state: &mut u64) -> u8 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 32) as u8
}

fn record<F>(name: &str, filter: &str, input: &[u8], workers: usize, compress: F)
where
    F: FnOnce(&[Trace]) -> Result<Vec<u8>, String>,
{
    if !name.contains(filter) {
        return;
    }
    let traces: Vec<Trace> = (0..workers).map(|_| Trace::default()).collect();
    let (outcome, bytes) = match catch_unwind(AssertUnwindSafe(|| compress(&traces))) {
        Ok(Ok(compressed)) => {
            let mut decoded = Vec::new();
            let outcome = match Decompressor::new(&compressed[..], 4096).read_to_end(&mut decoded) {
                Ok(_) if decoded == input => "ok".to_string(),
                Ok(_) => "decoded data differs".to_string(),
                Err(error) => format!("decode error: {:?}", error.kind()),
            };
            let mut hex = String::new();
            for byte in compressed {
                write!(&mut hex, "{:02x}", byte).unwrap();
            }
            (outcome, hex)
        }
        Ok(Err(error)) => (error, String::new()),
        Err(_) => ("encoder panicked".to_string(), String::new()),
    };
    let trace: Vec<String> = traces
        .iter()
        .map(|trace| trace.lock().unwrap().join(","))
        .collect();
    println!("{}\t{}\t{}\t{}", name, outcome, bytes, trace.join("|"));
}

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    let repeated = b"bread and butter and bread\n".repeat(160);
    let mut rng = 1u32;
    let noise: Vec<u8> = (0..4096)
        .map(|_| {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            (rng >> 24) as u8
        })
        .collect();
    for quality in 0..=11 {
        let params = BrotliEncoderParams {
            quality,
            ..Default::default()
        };
        for &(label, input) in &[
            ("empty", &b""[..]),
            ("repeated", &repeated[..]),
            ("noise", &noise[..]),
        ] {
            for &(input_size, output_size) in &[(4096, 4096), (127, 31)] {
                let name = format!(
                    "stream/{}/q{}/{}/{}",
                    label, quality, input_size, output_size
                );
                record(&name, &filter, input, 1, |traces| {
                    let mut output = Vec::new();
                    let written = BrotliCompressCustomAlloc(
                        &mut &input[..],
                        &mut output,
                        &mut vec![0; input_size],
                        &mut vec![0; output_size],
                        &params,
                        ExactAllocator(traces[0].clone()),
                    )
                    .map_err(|error| format!("encode error: {:?}", error.kind()))?;
                    assert_eq!(written, output.len());
                    Ok(output)
                });
            }
        }
    }

    // The borrowed-slice entry point had an observable alloc_cell(0) call.
    record("multi-slice/empty", &filter, b"", 1, |traces| {
        let params = BrotliEncoderParams::default();
        let mut allocators = [SendAlloc::new(
            ExactAllocator(traces[0].clone()),
            UnionHasher::Uninit,
        )];
        let mut output = vec![0; BrotliEncoderMaxCompressedSizeMulti(0, 1)];
        let written = CompressMultiSlice(
            &params,
            b"",
            &mut output,
            &mut allocators,
            &mut SingleThreadedSpawner::default(),
        )
        .map_err(|error| format!("encode error: {:?}", error))?;
        output.truncate(written);
        Ok(output)
    });

    let h10_input = [b'a'; 1440];
    let mut seed = 2u64.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let motif: Vec<_> = (0..29).map(|_| b'a' + next_byte(&mut seed) % 6).collect();
    let h10_pattern: Vec<_> = (0..513)
        .map(|i| {
            if next_byte(&mut seed) < 4 {
                b'x'
            } else {
                motif[i % motif.len()]
            }
        })
        .collect();
    for &(label, input, quality, workers) in &[
        ("short", &b"xxxx"[..], 10, 2),
        ("h10-pattern", &h10_pattern[..], 10, 2),
        ("window", &h10_input[..], 11, 3),
        ("repeated", &repeated[..], 9, 3),
    ] {
        for favor_cpu_efficiency in [false, true] {
            let name = format!(
                "multi/{}/q{}/{}-workers/reuse-{}",
                label, quality, workers, favor_cpu_efficiency
            );
            record(&name, &filter, input, workers, |traces| {
                let params = BrotliEncoderParams {
                    quality,
                    lgwin: 10,
                    favor_cpu_efficiency,
                    ..Default::default()
                };
                let mut input = Owned::new(Input(input.to_vec()));
                let mut allocators: Vec<_> = traces
                    .iter()
                    .map(|trace| SendAlloc::new(ExactAllocator(trace.clone()), UnionHasher::Uninit))
                    .collect();
                let mut output =
                    vec![
                        0;
                        BrotliEncoderMaxCompressedSizeMulti(input.view().slice().len(), workers)
                    ];
                let written =
                    compress_multi_no_threadpool(&params, &mut input, &mut output, &mut allocators)
                        .map_err(|error| format!("encode error: {:?}", error))?;
                output.truncate(written);
                Ok(output)
            });
        }
    }
}
