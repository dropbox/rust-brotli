#![cfg(feature = "std")]

extern crate brotli;

use brotli::{CompressorReader, Decompressor};
use std::io::Read;

#[test]
fn compressor_reader_accepts_empty_buffers() {
    let input = include_bytes!("../testdata/alice29.txt");
    let mut reader = CompressorReader::new(&input[..], 4096, 5, 20);
    let mut compressed = Vec::new();
    let mut buf = [0; 1000];
    loop {
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        let size = reader.read(&mut buf).unwrap();
        if size == 0 {
            break;
        }
        compressed.extend_from_slice(&buf[..size]);
    }

    let mut output = Vec::new();
    Decompressor::new(&compressed[..], 4096)
        .read_to_end(&mut output)
        .unwrap();
    assert_eq!(output, input);
}
