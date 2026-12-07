extern crate brotli;

use std::io::{Read, Write};
use std::sync::Arc;

use brotli::enc::compound_dictionary::{
    StandardPreparedDictionary, SHARED_BROTLI_MAX_COMPOUND_DICTS,
};
use brotli::enc::encode::{
    BrotliEncoderDestroyInstance, BrotliEncoderOperation, BrotliEncoderParameter,
    BrotliEncoderStateStruct,
};
use brotli::enc::{BrotliEncoderParams, StandardAlloc};
use brotli::{CheckedAllocator, CompressorReader, CompressorWriter, Decompressor, SliceWrapperMut};

const DICT_BASE: &[u8] = b"\
<div class=\"merchant-storefront-card\" data-component=\"product-tile\" data-currency=\"USD\">\
<img loading=\"lazy\" decoding=\"async\" srcset=\"/cdn/shop/files/product-400.webp 400w, /cdn/shop/files/product-800.webp 800w\">\
<script type=\"application/json\" data-variant-selector>{\"available\":true,\"inventory_policy\":\"deny\"}</script>\
<button class=\"shopify-payment-button__button\" data-testid=\"Checkout-button\">Buy it now</button>\
</div>\
<section class=\"predictive-search-drawer\" aria-live=\"polite\" role=\"dialog\">\
<input type=\"search\" name=\"q\" autocomplete=\"off\" placeholder=\"Search our store\">\
</section>";

const SAMPLE_PREFIX: &[u8] = b"<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Catalog</title></head><body>\
<section class=\"predictive-search-drawer\" aria-live=\"polite\" role=\"dialog\">\
<input type=\"search\" name=\"q\" autocomplete=\"off\" placeholder=\"Search our store\">\
</section>";

const SAMPLE_MIDDLE: &[u8] = b"<div class=\"merchant-storefront-card\" data-component=\"product-tile\" data-currency=\"USD\">\
<img loading=\"lazy\" decoding=\"async\" srcset=\"/cdn/shop/files/product-400.webp 400w, /cdn/shop/files/product-800.webp 800w\">\
<p>This comfortable everyday jacket is made from organic cotton and designed for durability.</p>\
<button class=\"shopify-payment-button__button\" data-testid=\"Checkout-button\">Buy it now</button></div>";

const SAMPLE_SUFFIX: &[u8] = b"<div class=\"merchant-storefront-card\" data-component=\"product-tile\" data-currency=\"USD\">\
<script type=\"application/json\" data-variant-selector>{\"available\":true,\"inventory_policy\":\"deny\"}</script>\
<p>Available in multiple sizes and colors with free shipping on orders over fifty dollars. \
Returns are accepted within thirty days of delivery for a full refund.</p>\
<button class=\"shopify-payment-button__button\" data-testid=\"Checkout-button\">Buy it now</button>\
</div></body></html>";

fn decompress_with_dicts(compressed: &[u8], dicts: &[&[u8]]) -> Vec<u8> {
    let mut dec = Decompressor::new(compressed, 4096);
    for &dict in dicts {
        let mut mem = CheckedAllocator(StandardAlloc::default())
            .try_alloc_cell::<u8>(dict.len())
            .unwrap();
        mem.slice_mut().copy_from_slice(dict);
        assert!(dec.attach_dictionary(mem));
    }
    let mut decoded = Vec::new();
    dec.read_to_end(&mut decoded)
        .expect("decompression with dictionary failed");
    decoded
}

fn compress_with_prepared(
    input: &[u8],
    dicts: &[Arc<StandardPreparedDictionary>],
    quality: u32,
    lgwin: u32,
    stream_offset: u32,
    finish: bool,
    bare_appendable: bool,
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
    for d in dicts {
        assert!(state.attach_prepared_dictionary_shared(Arc::clone(d)));
    }

    let mut out = Vec::new();
    let mut out_buf = [0u8; 4096];
    let mut avail_in = input.len();
    let mut in_off = 0;
    let mut total_out = Some(0usize);
    let op = if finish {
        BrotliEncoderOperation::BROTLI_OPERATION_FINISH
    } else {
        BrotliEncoderOperation::BROTLI_OPERATION_FLUSH
    };
    loop {
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        assert!(state.compress_stream(
            op,
            &mut avail_in,
            input,
            &mut in_off,
            &mut avail_out,
            &mut out_buf,
            &mut out_off,
            &mut total_out,
            &mut |_, _, _, _| (),
        ));
        out.extend_from_slice(&out_buf[..out_off]);
        if finish {
            if state.is_finished() {
                break;
            }
        } else if avail_in == 0 && !state.has_more_output() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut state);
    out
}

fn prepare_shared(source: &[u8]) -> Arc<StandardPreparedDictionary> {
    Arc::new(StandardPreparedDictionary::new(source).unwrap())
}

#[test]
fn compound_dictionary_roundtrip_all_qualities_and_windows() {
    let prepared = prepare_shared(DICT_BASE);
    let mut input = Vec::new();
    input.extend_from_slice(SAMPLE_PREFIX);
    input.extend_from_slice(SAMPLE_MIDDLE);
    input.extend_from_slice(SAMPLE_SUFFIX);

    for quality in 0..=11 {
        for &lgwin in &[10u32, 16, 22] {
            let compressed = compress_with_prepared(
                &input,
                &[Arc::clone(&prepared)],
                quality,
                lgwin,
                0,
                true,
                false,
            );
            let decoded = decompress_with_dicts(&compressed, &[DICT_BASE]);
            assert_eq!(
                decoded, input,
                "roundtrip mismatch at quality={quality}, lgwin={lgwin}"
            );
        }
    }
}

#[test]
fn compound_dictionary_larger_than_window_stays_addressable() {
    // lgwin=10 has a 1024-byte window. Build a ~4 KiB dictionary and a ~16 KiB
    // payload referencing dictionary chunks both early and after window wrap.
    let mut big_dict = Vec::new();
    for i in 0..10 {
        big_dict.extend_from_slice(format!("<!-- dict-marker-{i} -->").as_bytes());
        big_dict.extend_from_slice(DICT_BASE);
    }
    assert!(big_dict.len() > 4096);

    let mut payload = Vec::new();
    for i in 0..30 {
        payload.extend_from_slice(format!("<!-- page-chunk-{i} -->").as_bytes());
        payload.extend_from_slice(SAMPLE_MIDDLE);
        if i % 5 == 0 {
            payload.extend_from_slice(b"<!-- dict-marker-0 -->");
            payload.extend_from_slice(DICT_BASE);
        }
    }
    assert!(payload.len() > 12_000);

    let prepared = prepare_shared(&big_dict);
    for &quality in &[2u32, 5, 9, 10, 11] {
        let compressed = compress_with_prepared(
            &payload,
            &[Arc::clone(&prepared)],
            quality,
            10,
            0,
            true,
            false,
        );
        let decoded = decompress_with_dicts(&compressed, &[&big_dict]);
        assert_eq!(
            decoded, payload,
            "window-wrap mismatch at quality={quality}"
        );
    }
}

#[test]
fn compound_dictionary_keeps_static_dictionary_active() {
    // Payload mixes custom dictionary markup with standard English/HTML prose
    // (hit by the built-in static dictionary). CompoundDictionary should beat
    // both no-dictionary and legacy set_custom_dictionary (which disables static).
    let prepared = prepare_shared(DICT_BASE);
    let mut input = Vec::new();
    input.extend_from_slice(SAMPLE_PREFIX);
    input.extend_from_slice(SAMPLE_MIDDLE);
    input.extend_from_slice(SAMPLE_SUFFIX);

    let with_compound =
        compress_with_prepared(&input, &[Arc::clone(&prepared)], 6, 22, 0, true, false);
    let without_dict = compress_with_prepared(&input, &[], 6, 22, 0, true, false);

    // Legacy set_custom_dictionary
    let mut legacy_state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(legacy_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, 6));
    assert!(legacy_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 22));
    legacy_state.set_custom_dictionary(DICT_BASE.len(), DICT_BASE);
    let mut with_legacy = Vec::new();
    let mut out_buf = [0u8; 4096];
    let mut avail_in = input.len();
    let mut in_off = 0;
    let mut total_out = Some(0usize);
    loop {
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        assert!(legacy_state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
            &mut avail_in,
            &input,
            &mut in_off,
            &mut avail_out,
            &mut out_buf,
            &mut out_off,
            &mut total_out,
            &mut |_, _, _, _| (),
        ));
        with_legacy.extend_from_slice(&out_buf[..out_off]);
        if legacy_state.is_finished() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut legacy_state);

    assert_eq!(decompress_with_dicts(&with_compound, &[DICT_BASE]), input);
    assert!(
        with_compound.len() < without_dict.len(),
        "compound ({}) should beat no-dict ({})",
        with_compound.len(),
        without_dict.len()
    );
    assert!(
        with_compound.len() < with_legacy.len(),
        "compound ({}) should beat legacy custom dict ({}) by keeping static dict active",
        with_compound.len(),
        with_legacy.len()
    );
}

#[test]
fn compound_dictionary_with_stream_offset_stitching() {
    let prepared = prepare_shared(DICT_BASE);
    let mut expected = Vec::new();
    expected.extend_from_slice(SAMPLE_PREFIX);
    expected.extend_from_slice(SAMPLE_MIDDLE);
    expected.extend_from_slice(SAMPLE_SUFFIX);

    for &quality in &[2u32, 5, 9, 10, 11] {
        for &lgwin in &[10u32, 16, 22] {
            let mut combined = compress_with_prepared(
                SAMPLE_PREFIX,
                &[Arc::clone(&prepared)],
                quality,
                lgwin,
                0,
                false,
                false,
            );
            combined.extend_from_slice(&compress_with_prepared(
                SAMPLE_MIDDLE,
                &[Arc::clone(&prepared)],
                quality,
                lgwin,
                SAMPLE_PREFIX.len() as u32,
                false,
                false,
            ));
            combined.extend_from_slice(&compress_with_prepared(
                SAMPLE_SUFFIX,
                &[Arc::clone(&prepared)],
                quality,
                lgwin,
                (SAMPLE_PREFIX.len() + SAMPLE_MIDDLE.len()) as u32,
                true,
                false,
            ));
            assert_eq!(
                decompress_with_dicts(&combined, &[DICT_BASE]),
                expected,
                "compound+stream_offset mismatch at quality={quality}, lgwin={lgwin}"
            );
        }
    }

    // Also verify bare_stream + appendable + stream_offset + compound dictionary.
    let mut bare_combined = compress_with_prepared(
        SAMPLE_PREFIX,
        &[Arc::clone(&prepared)],
        6,
        22,
        0,
        true,
        true,
    );
    bare_combined.extend_from_slice(&compress_with_prepared(
        SAMPLE_MIDDLE,
        &[Arc::clone(&prepared)],
        6,
        22,
        SAMPLE_PREFIX.len() as u32,
        true,
        true,
    ));
    bare_combined.extend_from_slice(&compress_with_prepared(
        SAMPLE_SUFFIX,
        &[Arc::clone(&prepared)],
        6,
        22,
        (SAMPLE_PREFIX.len() + SAMPLE_MIDDLE.len()) as u32,
        true,
        false,
    ));
    assert_eq!(
        decompress_with_dicts(&bare_combined, &[DICT_BASE]),
        expected
    );
}

#[test]
fn compound_dictionary_multiple_chunks_and_limit() {
    let d1 = b"<div class=\"merchant-storefront-card\" data-component=\"product-tile\" data-currency=\"USD\">";
    let d2 = b"<script type=\"application/json\" data-variant-selector>{\"available\":true,\"inventory_policy\":\"deny\"}</script>";
    let d3 = b"<button class=\"shopify-payment-button__button\" data-testid=\"Checkout-button\">Buy it now</button>";

    let p1 = prepare_shared(d1);
    let p2 = prepare_shared(d2);
    let p3 = prepare_shared(d3);

    let mut input = Vec::new();
    input.extend_from_slice(SAMPLE_PREFIX);
    input.extend_from_slice(SAMPLE_MIDDLE);
    input.extend_from_slice(SAMPLE_SUFFIX);

    for &quality in &[2u32, 6, 10, 11] {
        let compressed = compress_with_prepared(
            &input,
            &[Arc::clone(&p1), Arc::clone(&p2), Arc::clone(&p3)],
            quality,
            16,
            0,
            true,
            false,
        );
        assert_eq!(
            decompress_with_dicts(&compressed, &[d1, d2, d3]),
            input,
            "multi-chunk dict mismatch at quality={quality}"
        );
    }

    // Attaching up to 15 chunks succeeds; the 16th is rejected.
    let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    for _ in 0..SHARED_BROTLI_MAX_COMPOUND_DICTS {
        assert!(state.attach_prepared_dictionary_shared(Arc::clone(&p1)));
    }
    assert!(!state.attach_prepared_dictionary_shared(Arc::clone(&p1)));
    BrotliEncoderDestroyInstance(&mut state);
}

#[test]
fn compound_dictionary_writer_and_reader_wrappers() {
    let prepared = prepare_shared(DICT_BASE);
    let mut input = Vec::new();
    input.extend_from_slice(SAMPLE_PREFIX);
    input.extend_from_slice(SAMPLE_MIDDLE);
    input.extend_from_slice(SAMPLE_SUFFIX);

    // CompressorWriter
    let params = BrotliEncoderParams {
        quality: 6,
        lgwin: 16,
        ..Default::default()
    };
    let mut writer = CompressorWriter::with_params(Vec::new(), 4096, &params);
    assert!(writer.attach_prepared_dictionary_shared(Arc::clone(&prepared)));
    writer.write_all(&input).unwrap();
    let written = writer.finish().unwrap();
    assert_eq!(decompress_with_dicts(&written, &[DICT_BASE]), input);

    // CompressorReader
    let mut reader = CompressorReader::with_params(&input[..], 4096, &params);
    assert!(reader.attach_prepared_dictionary_shared(Arc::clone(&prepared)));
    let mut read_compressed = Vec::new();
    reader.read_to_end(&mut read_compressed).unwrap();
    assert_eq!(decompress_with_dicts(&read_compressed, &[DICT_BASE]), input);

    // Owned attach_raw_dictionary (no_std-compatible path).
    let mut owned_state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(owned_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, 6));
    assert!(owned_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 16));
    assert!(owned_state.attach_raw_dictionary(DICT_BASE));
    let mut owned_out = Vec::new();
    let mut out_buf = [0u8; 4096];
    let mut avail_in = input.len();
    let mut in_off = 0;
    let mut total_out = Some(0usize);
    loop {
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        assert!(owned_state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
            &mut avail_in,
            &input,
            &mut in_off,
            &mut avail_out,
            &mut out_buf,
            &mut out_off,
            &mut total_out,
            &mut |_, _, _, _| (),
        ));
        owned_out.extend_from_slice(&out_buf[..out_off]);
        if owned_state.is_finished() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut owned_state);
    assert_eq!(decompress_with_dicts(&owned_out, &[DICT_BASE]), input);
}

#[test]
fn compound_dictionary_metablock_logging_and_edge_cases() {
    // Empty and tiny (< 8 bytes) dictionaries prepare and roundtrip cleanly.
    let empty_dict = prepare_shared(b"");
    let tiny_dict = prepare_shared(b"abc");
    let compressed = compress_with_prepared(
        SAMPLE_SUFFIX,
        &[empty_dict, tiny_dict],
        6,
        16,
        0,
        true,
        false,
    );
    assert_eq!(
        decompress_with_dicts(&compressed, &[b"", b"abc"]),
        SAMPLE_SUFFIX
    );

    // Metablock callback with both compound dictionary and stream_offset.
    let prepared = prepare_shared(DICT_BASE);
    let mut state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, 6));
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 22));
    assert!(state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_STREAM_OFFSET,
        SAMPLE_PREFIX.len() as u32,
    ));
    assert!(state.set_parameter(BrotliEncoderParameter::BROTLI_METABLOCK_CALLBACK, 1));
    assert!(state.attach_prepared_dictionary_shared(Arc::clone(&prepared)));

    let mut compound_copy_cmds = 0usize;
    let mut dict_cmds = 0usize;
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
                    match *cmd {
                        brotli::interface::Command::Copy(ref c)
                            if (c.distance as usize)
                                > SAMPLE_PREFIX.len() + SAMPLE_SUFFIX.len() =>
                        {
                            compound_copy_cmds += 1
                        }
                        brotli::interface::Command::Dict(_) => dict_cmds += 1,
                        _ => {}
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
        compound_copy_cmds > 0,
        "expected compound dictionary copy commands beyond local+stream_offset distance"
    );
    assert!(dict_cmds > 0, "expected static dictionary commands");

    // Attaching after initialization must fail.
    let mut init_state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    let _ = init_state.input_block_size();
    assert!(!init_state.attach_prepared_dictionary_shared(Arc::clone(&prepared)));
    BrotliEncoderDestroyInstance(&mut init_state);
}

#[test]
fn compound_dictionary_extend_last_command_across_blocks() {
    // Feed a long match from the dictionary split across two input blocks
    // (lgblock=16 => 64 KiB) so extend_last_command runs on a compound dict copy.
    let mut long_dict = Vec::new();
    for i in 0..1200 {
        long_dict.extend_from_slice(format!("entry-{:04}-payload-data;", i).as_bytes());
    }
    let prepared = prepare_shared(&long_dict);

    // Prefix of 65500 bytes + a match from long_dict straddling the 65536-byte block boundary.
    let mut input = vec![b'z'; 65_500];
    input.extend_from_slice(&long_dict[..200]);
    input.extend_from_slice(b" trailing bytes");

    let compressed = compress_with_prepared(&input, &[prepared], 6, 20, 0, true, false);
    assert_eq!(decompress_with_dicts(&compressed, &[&long_dict]), input);
}

#[test]
fn compound_dictionary_suppressed_in_catable_mode() {
    // Regression: catable segments must be concatenable after arbitrary
    // predecessor bytes, so prepared dictionary matches must be suppressed.
    let prepared = prepare_shared(DICT_BASE);
    let prefix = vec![b'P'; 1024];
    let mut suffix = b"XY".to_vec();
    suffix.extend_from_slice(DICT_BASE);

    // Compress prefix as bare+appendable (no dictionary).
    let mut combined = compress_with_prepared(&prefix, &[], 6, 16, 0, true, true);

    // Compress suffix as catable+bare with prepared dictionary attached.
    let mut cat_state = BrotliEncoderStateStruct::new(StandardAlloc::default());
    assert!(cat_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, 6));
    assert!(cat_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_LGWIN, 16));
    assert!(cat_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_CATABLE, 1));
    assert!(cat_state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_BARE_STREAM, 1));
    assert!(cat_state.attach_prepared_dictionary_shared(prepared));
    let mut out_buf = [0u8; 4096];
    let mut avail_in = suffix.len();
    let mut in_off = 0;
    let mut total_out = Some(0usize);
    loop {
        let mut avail_out = out_buf.len();
        let mut out_off = 0;
        assert!(cat_state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
            &mut avail_in,
            &suffix,
            &mut in_off,
            &mut avail_out,
            &mut out_buf,
            &mut out_off,
            &mut total_out,
            &mut |_, _, _, _| (),
        ));
        combined.extend_from_slice(&out_buf[..out_off]);
        if cat_state.is_finished() {
            break;
        }
    }
    BrotliEncoderDestroyInstance(&mut cat_state);
    combined.push(0x03);

    let mut expected = prefix;
    expected.extend_from_slice(&suffix);
    assert_eq!(decompress_with_dicts(&combined, &[DICT_BASE]), expected);
}
