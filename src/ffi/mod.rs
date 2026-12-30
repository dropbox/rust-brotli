pub mod alloc_util;
pub mod broccoli;
pub mod compressor;
pub mod decompressor;
pub mod multicompress;

/// Whether two byte ranges share a byte. The entry points that take an input buffer
/// and an output buffer turn them into a `&[u8]` and a `&mut [u8]`, which alias when
/// the ranges meet, so they test this before building either one.
pub(crate) fn byte_ranges_overlap(a: *const u8, a_len: usize, b: *const u8, b_len: usize) -> bool {
    if a_len == 0 || b_len == 0 {
        return false;
    }
    let (a_start, b_start) = (a as usize, b as usize);
    if a_start <= b_start {
        b_start - a_start < a_len
    } else {
        a_start - b_start < b_len
    }
}
