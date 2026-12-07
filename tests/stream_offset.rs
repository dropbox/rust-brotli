extern crate brotli;

use std::io::Read;

use brotli::enc::encode::{
    BrotliEncoderDestroyInstance, BrotliEncoderOperation, BrotliEncoderParameter,
    BrotliEncoderStateStruct,
};
use brotli::enc::StandardAlloc;
use brotli::Decompressor;

fn decompress(compressed: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::new();
    if let Err(err) = Decompressor::new(compressed, 4096).read_to_end(&mut decoded) {
        let mut state = brotli::BrotliState::new(
            StandardAlloc::default(),
            StandardAlloc::default(),
            StandardAlloc::default(),
        );
        let mut avail_in = compressed.len();
        let mut in_off = 0;
        let mut out_buf = [0u8; 4096];
        let mut total_out = 0;
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        let res = brotli::BrotliDecompressStream(
            &mut avail_in,
            &mut in_off,
            compressed,
            &mut avail_out,
            &mut out_off,
            &mut out_buf,
            &mut total_out,
            &mut state,
        );
        panic!(
            "decompression failed: {:?} (res={:?}, error_code={:?}, in_off={}/{}, out_off={}, first_bytes={:02x?})",
            err,
            res,
            state.error_code,
            in_off,
            compressed.len(),
            out_off,
            &compressed[..compressed.len().min(32)]
        );
    }
    decoded
}

fn compress_chunk(
    input: &[u8],
    quality: u32,
    lgwin: u32,
    stream_offset: u32,
    finish: bool,
    bare_appendable: bool,
    feed_chunk_size: Option<usize>,
) -> Vec<u8> {
    let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, quality));
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, lgwin));
    if stream_offset != 0 {
        assert!(state.set_parameter(
            BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET,
            stream_offset,
        ));
    }
    if bare_appendable {
        assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_APPENDABLE, 1));
        assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_BARE_STREAM, 1));
    }

    let mut out = Vec::new();
    let mut out_buf = [0u8; 4096];
    let mut total_out = Some(0usize);

    let step = feed_chunk_size.unwrap_or(input.len().max(1));
    let mut pos = 0;

    if feed_chunk_size.is_some() {
        while pos < input.len() {
            let end = (pos + step).min(input.len());
            let mut avail_in = end - pos;
            let mut in_offset = pos;
            let op = if end == input.len() {
                if finish {
                    BrotliEncoderOperation::BROTLI_OPERATION_FINISH
                } else {
                    BrotliEncoderOperation::BROTLI_OPERATION_FLUSH
                }
            } else {
                BrotliEncoderOperation::BROTLI_OPERATION_FLUSH
            };
            loop {
                let mut avail_out = out_buf.len();
                let mut out_offset = 0;
                assert!(state.compress_stream(
                    op,
                    &mut avail_in,
                    input,
                    &mut in_offset,
                    &mut avail_out,
                    &mut out_buf,
                    &mut out_offset,
                    &mut total_out,
                    &mut |_, _, _, _| (),
                ));
                out.extend_from_slice(&out_buf[..out_offset]);
                if avail_in == 0 && !state.has_more_output() {
                    break;
                }
            }
            pos = end;
        }
    }

    if feed_chunk_size.is_none() || input.is_empty() {
        let mut avail_in = input.len();
        let mut in_offset = 0;
        let op = if finish {
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH
        } else {
            BrotliEncoderOperation::BROTLI_OPERATION_FLUSH
        };
        loop {
            let mut avail_out = out_buf.len();
            let mut out_offset = 0;
            assert!(state.compress_stream(
                op,
                &mut avail_in,
                input,
                &mut in_offset,
                &mut avail_out,
                &mut out_buf,
                &mut out_offset,
                &mut total_out,
                &mut |_, _, _, _| (),
            ));
            out.extend_from_slice(&out_buf[..out_offset]);
            if finish {
                if state.is_finished() {
                    break;
                }
            } else if avail_in == 0 && !state.has_more_output() {
                break;
            }
        }
    }

    BrotliEncoderDestroyInstance(&mut state);
    out
}

const SAMPLE_PREFIX: &[u8] = b"<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Storefront Page</title><link rel=\"stylesheet\" href=\"/assets/theme.css\"></head><body>\
<header><nav><a href=\"/\">Home</a><a href=\"/collections/all\">Catalog</a></nav></header>";

const SAMPLE_SUFFIX: &[u8] = b"<main><section class=\"product-grid\">\
<article class=\"product-card\"><h2>Classic Cotton T-Shirt</h2>\
<p>This comfortable everyday shirt is made from organic cotton and designed for durability. \
Available in multiple sizes and colors with free shipping on orders over fifty dollars.</p>\
<button type=\"submit\" class=\"add-to-cart\">Add to cart</button></article>\
<article class=\"product-card\"><h2>Classic Cotton T-Shirt</h2>\
<p>This comfortable everyday shirt is made from organic cotton and designed for durability. \
Available in multiple sizes and colors with free shipping on orders over fifty dollars.</p>\
<button type=\"submit\" class=\"add-to-cart\">Add to cart</button></article>\
</section></main><footer><p>Copyright 2026 Example Store. All rights reserved.</p></footer></body></html>";

#[test]
fn stream_offset_roundtrip_all_qualities() {
    let mut expected = Vec::new();
    expected.extend_from_slice(SAMPLE_PREFIX);
    expected.extend_from_slice(SAMPLE_SUFFIX);

    for quality in 0..=11 {
        for &lgwin in &[10u32, 16, 22] {
            let mut combined = compress_chunk(SAMPLE_PREFIX, quality, lgwin, 0, false, false, None);
            let suffix = compress_chunk(
                SAMPLE_SUFFIX,
                quality,
                lgwin,
                SAMPLE_PREFIX.len() as u32,
                true,
                false,
                None,
            );
            combined.extend_from_slice(&suffix);
            let decoded = decompress(&combined);
            assert_eq!(
                decoded, expected,
                "roundtrip mismatch at quality={quality}, lgwin={lgwin}"
            );
        }
    }
}

#[test]
fn stream_offset_keeps_static_dictionary_active() {
    // Compare suffix compressed with stream_offset (static dict enabled) against
    // catable + bare_stream (static dict disabled). On English/HTML prose rich in
    // static dictionary words, stream_offset should compress strictly smaller.
    let quality = 6;
    let lgwin = 22;

    let offset_suffix = compress_chunk(
        SAMPLE_SUFFIX,
        quality,
        lgwin,
        SAMPLE_PREFIX.len() as u32,
        true,
        false,
        None,
    );

    let mut catable_state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(catable_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, quality));
    assert!(catable_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, lgwin));
    assert!(catable_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_CATABLE, 1));
    assert!(catable_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_BARE_STREAM, 1));
    let mut catable_suffix = Vec::new();
    let mut out_buf = [0u8; 4096];
    let mut avail_in = SAMPLE_SUFFIX.len();
    let mut in_offset = 0;
    let mut total_out = Some(0usize);
    loop {
        let mut avail_out = out_buf.len();
        let mut out_offset = 0;
        assert!(catable_state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
            &mut avail_in,
            SAMPLE_SUFFIX,
            &mut in_offset,
            &mut avail_out,
            &mut out_buf,
            &mut out_offset,
            &mut total_out,
            &mut |_, _, _, _| (),
        ));
        catable_suffix.extend_from_slice(&out_buf[..out_offset]);
        if catable_state.is_finished() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut catable_state);

    assert!(
        offset_suffix.len() < catable_suffix.len(),
        "expected stream_offset ({}) to beat catable ({}) by keeping static dictionary active",
        offset_suffix.len(),
        catable_suffix.len()
    );
}

#[test]
fn stream_offset_clamps_above_max_backward_limit() {
    // lgwin=10 has max_backward_limit = 1024 - 16 = 1008.
    let prefix = SAMPLE_PREFIX.repeat(12); // > 2000 bytes > 1008
    assert!(prefix.len() > 1024);

    let mut expected = Vec::new();
    expected.extend_from_slice(&prefix);
    expected.extend_from_slice(SAMPLE_SUFFIX);

    for &quality in &[2u32, 6, 9, 10, 11] {
        for &offset in &[prefix.len() as u32, 1u32 << 30] {
            let mut combined = compress_chunk(&prefix, quality, 10, 0, false, false, None);
            let suffix = compress_chunk(SAMPLE_SUFFIX, quality, 10, offset, true, false, None);
            combined.extend_from_slice(&suffix);
            assert_eq!(
                decompress(&combined),
                expected,
                "clamped offset mismatch at quality={quality}, offset={offset}"
            );
        }
    }
}

#[test]
fn stream_offset_three_part_stitching() {
    let p1 = SAMPLE_PREFIX;
    let p2 =
        b"<div><p>The quick brown fox jumps over the lazy dog in the middle of the page.</p></div>";
    let p3 = SAMPLE_SUFFIX;

    let mut expected = Vec::new();
    expected.extend_from_slice(p1);
    expected.extend_from_slice(p2);
    expected.extend_from_slice(p3);

    for &quality in &[0u32, 1, 2, 5, 9, 10, 11] {
        let mut combined = compress_chunk(p1, quality, 18, 0, false, false, None);
        combined.extend_from_slice(&compress_chunk(
            p2,
            quality,
            18,
            p1.len() as u32,
            false,
            false,
            None,
        ));
        combined.extend_from_slice(&compress_chunk(
            p3,
            quality,
            18,
            (p1.len() + p2.len()) as u32,
            true,
            false,
            None,
        ));
        assert_eq!(
            decompress(&combined),
            expected,
            "3-part stitch failed at quality={quality}"
        );
    }
}

#[test]
fn stream_offset_short_empty_and_byte_by_byte_suffixes() {
    let short_prefixes: &[&[u8]] = &[b"x", b"xy", SAMPLE_PREFIX];
    let suffixes: &[&[u8]] = &[b"", b"a", b"ab", b"abc", b"the quick brown fox"];

    for &prefix in short_prefixes {
        for &suffix in suffixes {
            let mut expected = Vec::new();
            expected.extend_from_slice(prefix);
            expected.extend_from_slice(suffix);

            for &quality in &[0u32, 1, 5, 10, 11] {
                let mut combined = compress_chunk(prefix, quality, 16, 0, false, false, None);
                combined.extend_from_slice(&compress_chunk(
                    suffix,
                    quality,
                    16,
                    prefix.len() as u32,
                    true,
                    false,
                    None,
                ));
                assert_eq!(
                    decompress(&combined),
                    expected,
                    "short/empty suffix failed: prefix_len={}, suffix_len={}, quality={}",
                    prefix.len(),
                    suffix.len(),
                    quality
                );
            }
        }
    }

    // Feed suffix 1 byte at a time with flush after each byte to exercise
    // the 1-byte -> 2-byte uncompressed flint transition.
    let mut expected = Vec::new();
    expected.extend_from_slice(SAMPLE_PREFIX);
    expected.extend_from_slice(&SAMPLE_SUFFIX[..64]);
    let mut combined = compress_chunk(SAMPLE_PREFIX, 6, 16, 0, false, false, None);
    combined.extend_from_slice(&compress_chunk(
        &SAMPLE_SUFFIX[..64],
        6,
        16,
        SAMPLE_PREFIX.len() as u32,
        true,
        false,
        Some(1),
    ));
    assert_eq!(decompress(&combined), expected);
}

#[test]
fn stream_offset_with_bare_appendable_streams() {
    let p1 = SAMPLE_PREFIX;
    let p2 = b"<section><p>Dynamic slot content injected at request time.</p></section>";
    let p3 = SAMPLE_SUFFIX;

    let mut expected = Vec::new();
    expected.extend_from_slice(p1);
    expected.extend_from_slice(p2);
    expected.extend_from_slice(p3);

    for &quality in &[2u32, 6, 9, 10, 11] {
        let mut combined = compress_chunk(p1, quality, 22, 0, true, true, None);
        combined.extend_from_slice(&compress_chunk(
            p2,
            quality,
            22,
            p1.len() as u32,
            true,
            true,
            None,
        ));
        combined.extend_from_slice(&compress_chunk(
            p3,
            quality,
            22,
            (p1.len() + p2.len()) as u32,
            true,
            false,
            None,
        ));
        assert_eq!(
            decompress(&combined),
            expected,
            "bare+stream_offset failed at quality={quality}"
        );
    }
}

#[test]
fn stream_offset_parameter_validation() {
    let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET,
        1u32 << 30,
    ));
    assert_eq!(state.params.stream_offset, 1usize << 30);

    // Values > 2^30 are rejected and leave the previous value untouched.
    assert!(!state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET,
        (1u32 << 30) + 1,
    ));
    assert_eq!(state.params.stream_offset, 1usize << 30);

    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET, 42));
    assert_eq!(state.params.stream_offset, 42);

    // Trigger initialization; setting parameters afterwards must fail.
    let _ = state.input_block_size();
    assert!(!state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET, 100));

    BrotliEncoderDestroyInstance(&mut state);
}

#[test]
fn stream_offset_large_multi_metablock_and_ringbuffer_wrap() {
    // Generate a self-contained ~100 KiB corpus (avoids referencing testdata/,
    // which is excluded from the published crate archive).
    let mut data = Vec::with_capacity(100_000);
    let mut idx = 0u32;
    while data.len() < 100_000 {
        data.extend_from_slice(SAMPLE_PREFIX);
        data.extend_from_slice(format!("<!-- block {} -->", idx).as_bytes());
        data.extend_from_slice(SAMPLE_SUFFIX);
        idx += 1;
    }
    let data = &data[..];
    // Split around lgwin=10 max_backward_limit (1008) and mid-file to exercise
    // multi-metablock emission, extend_last_command, and ringbuffer wrap.
    for &(split, lgwin) in &[
        (1007usize, 10u32),
        (1008, 10),
        (1009, 10),
        (4096, 16),
        (70_000, 16),
        (5000, 22),
    ] {
        let (prefix, suffix) = data.split_at(split);
        for &quality in &[0u32, 1, 2, 5, 9, 10, 11] {
            let mut combined = compress_chunk(prefix, quality, lgwin, 0, false, false, None);
            combined.extend_from_slice(&compress_chunk(
                suffix,
                quality,
                lgwin,
                prefix.len() as u32,
                true,
                false,
                None,
            ));
            assert_eq!(
                decompress(&combined),
                data,
                "large roundtrip failed at split={split}, lgwin={lgwin}, quality={quality}"
            );
        }
    }
}

#[test]
fn stream_offset_incompressible_suffix_fallback() {
    // Pseudo-random incompressible suffix triggers WriteMetaBlockInternal's
    // uncompressed fallback after the 2-byte flint metablock is already in storage_.
    let mut state = 0x1234_5678_9abc_def0u64;
    let suffix: Vec<u8> = (0..4096)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect();

    let mut expected = Vec::new();
    expected.extend_from_slice(SAMPLE_PREFIX);
    expected.extend_from_slice(&suffix);

    for &quality in &[2u32, 6, 9, 10, 11] {
        let mut combined = compress_chunk(SAMPLE_PREFIX, quality, 16, 0, false, false, None);
        combined.extend_from_slice(&compress_chunk(
            &suffix,
            quality,
            16,
            SAMPLE_PREFIX.len() as u32,
            true,
            false,
            None,
        ));
        assert_eq!(
            decompress(&combined),
            expected,
            "incompressible suffix fallback failed at quality={quality}"
        );
    }
}

#[test]
fn stream_offset_low_quality_flush_then_emit_metadata() {
    let prefix = SAMPLE_PREFIX;
    let part_a = b"hello world";
    let meta = b"meta";
    let part_b = b" trailing text";

    let mut expected = Vec::new();
    expected.extend_from_slice(prefix);
    expected.extend_from_slice(part_a);
    expected.extend_from_slice(part_b);

    for &quality in &[0u32, 1] {
        let mut combined = compress_chunk(prefix, quality, 18, 0, false, false, None);

        let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
        assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, quality));
        assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 18));
        assert!(state.set_parameter(
            BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET,
            prefix.len() as u32,
        ));

        let mut out_buf = [0u8; 4096];
        let mut total_out = Some(0usize);

        // Flush part_a
        let mut avail_in = part_a.len();
        let mut in_off = 0;
        loop {
            let mut avail_out = out_buf.len();
            let mut out_off = 0;
            assert!(state.compress_stream(
                BrotliEncoderOperation::BROTLI_OPERATION_FLUSH,
                &mut avail_in,
                part_a,
                &mut in_off,
                &mut avail_out,
                &mut out_buf,
                &mut out_off,
                &mut total_out,
                &mut |_, _, _, _| (),
            ));
            combined.extend_from_slice(&out_buf[..out_off]);
            if avail_in == 0 && !state.has_more_output() {
                break;
            }
        }

        // Emit metadata block (previously hung because last_flush_pos_ was stale)
        let mut avail_in = meta.len();
        let mut in_off = 0;
        loop {
            let mut avail_out = out_buf.len();
            let mut out_off = 0;
            assert!(state.compress_stream(
                BrotliEncoderOperation::BROTLI_OPERATION_EMIT_METADATA,
                &mut avail_in,
                meta,
                &mut in_off,
                &mut avail_out,
                &mut out_buf,
                &mut out_off,
                &mut total_out,
                &mut |_, _, _, _| (),
            ));
            combined.extend_from_slice(&out_buf[..out_off]);
            if avail_in == 0 && !state.has_more_output() {
                break;
            }
        }

        // Finish with part_b
        let mut avail_in = part_b.len();
        let mut in_off = 0;
        loop {
            let mut avail_out = out_buf.len();
            let mut out_off = 0;
            assert!(state.compress_stream(
                BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
                &mut avail_in,
                part_b,
                &mut in_off,
                &mut avail_out,
                &mut out_buf,
                &mut out_off,
                &mut total_out,
                &mut |_, _, _, _| (),
            ));
            combined.extend_from_slice(&out_buf[..out_off]);
            if state.is_finished() {
                break;
            }
        }
        BrotliEncoderDestroyInstance(&mut state);

        assert_eq!(
            decompress(&combined),
            expected,
            "low-quality flush+metadata failed at quality={quality}"
        );
    }
}

#[test]
fn stream_offset_metablock_logging_decodes_static_dictionary() {
    let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, 6));
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 22));
    assert!(state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET,
        SAMPLE_PREFIX.len() as u32,
    ));
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_METABLOCK_CALLBACK, 1));

    let mut dict_commands = 0usize;
    let mut suffix_out = Vec::new();
    let mut out_buf = [0u8; 4096];
    let mut avail_in = SAMPLE_SUFFIX.len();
    let mut in_off = 0;
    let mut total_out = Some(0usize);
    loop {
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        assert!(state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
            &mut avail_in,
            SAMPLE_SUFFIX,
            &mut in_off,
            &mut avail_out,
            &mut out_buf,
            &mut out_off,
            &mut total_out,
            &mut |_, cmds, _, _| {
                for cmd in cmds.iter() {
                    if let brotli::interface::Command::Dict(_) = *cmd {
                        dict_commands += 1;
                    }
                }
            },
        ));
        suffix_out.extend_from_slice(&out_buf[..out_off]);
        if state.is_finished() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut state);

    assert!(
        dict_commands > 0,
        "expected static dictionary commands with stream_offset != 0"
    );

    let mut combined = compress_chunk(SAMPLE_PREFIX, 6, 22, 0, false, false, None);
    combined.extend_from_slice(&suffix_out);
    let mut expected = Vec::new();
    expected.extend_from_slice(SAMPLE_PREFIX);
    expected.extend_from_slice(SAMPLE_SUFFIX);
    assert_eq!(decompress(&combined), expected);
}

#[test]
fn stream_offset_ignores_legacy_raw_custom_dictionary() {
    let prefix = SAMPLE_PREFIX;
    let suffix = SAMPLE_SUFFIX;
    let fake_dict = b"Classic Cotton T-Shirt organic cotton durability Add to cart";

    // Predecessor compressed with the raw custom dictionary (and flushed).
    let mut prefix_state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(prefix_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, 6));
    assert!(prefix_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 22));
    prefix_state.set_custom_dictionary(fake_dict.len(), fake_dict);
    let mut combined = Vec::new();
    let mut out_buf = [0u8; 4096];
    let mut avail_in = prefix.len();
    let mut in_off = 0;
    let mut total_out = Some(0usize);
    loop {
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        assert!(prefix_state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FLUSH,
            &mut avail_in,
            prefix,
            &mut in_off,
            &mut avail_out,
            &mut out_buf,
            &mut out_off,
            &mut total_out,
            &mut |_, _, _, _| (),
        ));
        combined.extend_from_slice(&out_buf[..out_off]);
        if avail_in == 0 && !prefix_state.has_more_output() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut prefix_state);

    // Continuation with stream_offset + set_custom_dictionary disables static
    // dictionary and avoids corrupt ringbuffer-seeded distances.
    let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, 6));
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 22));
    assert!(state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET,
        prefix.len() as u32,
    ));
    state.set_custom_dictionary(fake_dict.len(), fake_dict);

    let mut avail_in = suffix.len();
    let mut in_off = 0;
    let mut total_out = Some(0usize);
    loop {
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        assert!(state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
            &mut avail_in,
            suffix,
            &mut in_off,
            &mut avail_out,
            &mut out_buf,
            &mut out_off,
            &mut total_out,
            &mut |_, _, _, _| (),
        ));
        combined.extend_from_slice(&out_buf[..out_off]);
        if state.is_finished() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut state);

    let mut expected = Vec::new();
    expected.extend_from_slice(prefix);
    expected.extend_from_slice(suffix);

    // Decompress with the same raw custom dictionary attached.
    let mut dict_mem = brotli::CheckedAllocator(StandardAlloc::default())
        .try_alloc_cell::<u8>(fake_dict.len())
        .unwrap();
    brotli::SliceWrapperMut::slice_mut(&mut dict_mem).copy_from_slice(fake_dict);
    let mut dec = Decompressor::new(&combined[..], 4096);
    assert!(dec.attach_dictionary(dict_mem));
    let mut decoded_with_dict = Vec::new();
    dec.read_to_end(&mut decoded_with_dict)
        .expect("decompression with attached dictionary failed");
    assert_eq!(decoded_with_dict, expected);
}

#[test]
fn stream_offset_rejected_by_compress_multi() {
    use brotli::enc::{
        compress_multi_no_threadpool, BrotliEncoderMaxCompressedSizeMulti, BrotliEncoderParams,
        Owned, SendAlloc, UnionHasher,
    };
    use brotli::SliceWrapper;

    struct Input(Vec<u8>);
    impl SliceWrapper<u8> for Input {
        fn slice(&self) -> &[u8] {
            &self.0
        }
    }

    let mut owned_input = Owned::new(Input(SAMPLE_SUFFIX.to_vec()));
    let params = BrotliEncoderParams {
        quality: 6,
        lgwin: 22,
        stream_offset: SAMPLE_PREFIX.len(),
        ..Default::default()
    };
    let mut allocators = vec![
        SendAlloc::new(StandardAlloc::default(), UnionHasher::Uninit),
        SendAlloc::new(StandardAlloc::default(), UnionHasher::Uninit),
    ];
    let mut output = vec![0xAAu8; BrotliEncoderMaxCompressedSizeMulti(SAMPLE_SUFFIX.len(), 2)];
    let res = compress_multi_no_threadpool(&params, &mut owned_input, &mut output, &mut allocators);
    assert!(res.is_err());
    assert!(
        output.iter().all(|&b| b == 0xAA),
        "expected early rejection before writing to output"
    );
}

#[test]
fn stream_offset_quality_2_large_window_static_dictionary() {
    // Regression: quality 2 with large_window and a large stream_offset can emit
    // static-dictionary distance symbols >= 64, which exceed try_store_meta_block_fast's
    // 64-entry fixed distance table.
    let suffix = b"s\x00sophisticated";
    let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, 2));
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LARGE_WINDOW, 1));
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 27));
    assert!(state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET,
        1u32 << 26,
    ));

    let mut out = Vec::new();
    let mut out_buf = [0u8; 4096];
    let mut avail_in = suffix.len();
    let mut in_off = 0;
    let mut total_out = Some(0usize);
    loop {
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        assert!(state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
            &mut avail_in,
            suffix,
            &mut in_off,
            &mut avail_out,
            &mut out_buf,
            &mut out_off,
            &mut total_out,
            &mut |_, _, _, _| (),
        ));
        out.extend_from_slice(&out_buf[..out_off]);
        if state.is_finished() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut state);
    assert!(!out.is_empty());
}
