//! Checked conversions from the pointer and length pairs that C callers pass in.
//!
//! `slice::from_raw_parts` requires a non-null, aligned pointer and a length whose size in bytes
//! fits in an `isize`. Breaking that is undefined behavior, and debug builds abort on it with a
//! precondition check that `catch_unwind` cannot recover from. The decoder FFI in
//! brotli-decompressor checks these before it forms a slice; these helpers give the encoder,
//! multithreaded encoder and Broccoli entry points the same checks.

use core::slice;

/// Whether `data` and `len` meet `slice::from_raw_parts`'s requirements on the pointer itself.
/// A zero length is always accepted, since that never reads through `data`.
pub(crate) fn is_valid_slice_ptr<T>(data: *const T, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    if data.is_null() || (data as usize) % core::mem::align_of::<T>() != 0 {
        return false;
    }
    let size = match len.checked_mul(core::mem::size_of::<T>()) {
        Some(size) if size <= isize::MAX as usize => size,
        _ => return false,
    };
    (data as usize).checked_add(size).is_some()
}

/// Whether two byte ranges share any byte. A caller-supplied input that overlaps the output
/// would otherwise become a shared slice aliasing a mutable one.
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

/// Borrows `len` elements at `data`, or returns `None` if the pair cannot form a slice.
///
/// # Safety
///
/// When this returns `Some`, the `len` elements at `data` must be initialized, readable and not
/// written through any other pointer for `'a`, as the C API already requires of its callers.
pub(crate) unsafe fn checked_slice<'a, T>(data: *const T, len: usize) -> Option<&'a [T]> {
    if !is_valid_slice_ptr(data, len) {
        return None;
    }
    if len == 0 {
        return Some(&[]);
    }
    // SAFETY: `data` is non-null and aligned and `len` elements fit in an `isize` without
    // wrapping the address space (checked above); the caller guarantees the memory is valid.
    Some(slice::from_raw_parts(data, len))
}

/// Mutably borrows `len` elements at `data`, or returns `None` if the pair cannot form a slice.
///
/// # Safety
///
/// When this returns `Some`, the `len` elements at `data` must be initialized, writable and not
/// accessed through any other pointer for `'a`, as the C API already requires of its callers.
pub(crate) unsafe fn checked_slice_mut<'a, T>(data: *mut T, len: usize) -> Option<&'a mut [T]> {
    if !is_valid_slice_ptr(data, len) {
        return None;
    }
    if len == 0 {
        return Some(&mut []);
    }
    // SAFETY: as in `checked_slice`; the caller guarantees nothing else aliases the memory.
    Some(slice::from_raw_parts_mut(data, len))
}

/// Borrows a C caller's stream buffers, `*available_in` bytes at `*next_in` and `*available_out`
/// bytes at `*next_out`, or returns `None` if a pointer is null where it is read, a pair cannot
/// form a slice, or the input overlaps the output (a shared slice may not alias a mutable one).
///
/// # Safety
///
/// Each non-null pointer must be valid to read, and the buffers valid for their lengths, as the
/// C API requires of its callers.
pub(crate) unsafe fn stream_buffers<'a>(
    next_in: *const *const u8,
    available_in: *const usize,
    next_out: *const *mut u8,
    available_out: *const usize,
) -> Option<(&'a [u8], &'a mut [u8])> {
    if available_in.is_null() || available_out.is_null() {
        return None;
    }
    let (input_len, output_len) = (*available_in, *available_out);
    if (input_len != 0 && next_in.is_null()) || (output_len != 0 && next_out.is_null()) {
        return None;
    }
    // A pointer that goes with a zero length is never read, nor written back.
    let input = if input_len != 0 {
        *next_in
    } else {
        core::ptr::null()
    };
    let output = if output_len != 0 {
        *next_out
    } else {
        core::ptr::null_mut()
    };
    if byte_ranges_overlap(input, input_len, output, output_len) {
        return None;
    }
    Some((
        checked_slice(input, input_len)?,
        checked_slice_mut(output, output_len)?,
    ))
}

/// Moves a C caller's cursor past the `used` elements of `buf` that a call consumed: `*next`
/// goes to the element after them and `*available` to what is left of `buf`. Returns `false`,
/// changing nothing, if `used` runs past `buf`.
///
/// The new cursor is derived from `buf` with bounds-checked slicing, so it never points past the
/// buffer the caller passed in, whatever the callee reported. Nothing is written through `next`
/// when nothing was used, so a null pointer that came with a zero length stays null.
///
/// # Safety
///
/// `next` and `available` must be valid for writes, and `buf` must be the slice the caller's
/// `(*next, *available)` described.
pub(crate) unsafe fn advance_cursor<T>(
    next: *mut *const T,
    available: *mut usize,
    buf: &[T],
    used: usize,
) -> bool {
    match buf.get(used..) {
        Some(rest) => {
            if used != 0 {
                *next = rest.as_ptr();
            }
            *available = rest.len();
            true
        }
        None => false,
    }
}

/// The output-buffer counterpart of `advance_cursor`.
///
/// # Safety
///
/// As for `advance_cursor`.
pub(crate) unsafe fn advance_cursor_mut<T>(
    next: *mut *mut T,
    available: *mut usize,
    buf: &mut [T],
    used: usize,
) -> bool {
    match buf.get_mut(used..) {
        Some(rest) => {
            if used != 0 {
                *next = rest.as_mut_ptr();
            }
            *available = rest.len();
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_checked_slice_rejects_invalid_pointers() {
        let words = [0u32; 2];
        let misaligned = (words.as_ptr() as *const u8).wrapping_add(1) as *const u32;
        unsafe {
            assert!(checked_slice::<u8>(core::ptr::null(), 1).is_none());
            assert_eq!(checked_slice::<u8>(core::ptr::null(), 0), Some(&[][..]));
            assert!(checked_slice(misaligned, 1).is_none());
            assert!(checked_slice(words.as_ptr(), usize::MAX / 2).is_none());
            assert!(checked_slice(words.as_ptr() as *const u8, isize::MAX as usize + 1).is_none());
            assert!(checked_slice(usize::MAX as *const u8, 2).is_none());
            assert_eq!(checked_slice(words.as_ptr(), 2), Some(&words[..]));
        }
    }

    #[test]
    fn test_stream_buffers_rejects_overlap() {
        let mut buf = [0u8; 8];
        let input = buf.as_ptr();
        let output = buf.as_mut_ptr().wrapping_add(4);
        let (mut available_in, mut available_out) = (5usize, 4usize);
        unsafe {
            assert!(stream_buffers(&input, &available_in, &output, &available_out).is_none());
            available_in = 4;
            assert!(stream_buffers(&input, &available_in, &output, &available_out).is_some());
            available_out = 0;
            let null_out: *mut u8 = core::ptr::null_mut();
            assert!(stream_buffers(&input, &available_in, &null_out, &available_out).is_some());
        }
    }

    #[test]
    fn test_advance_cursor_stays_in_bounds() {
        let buf = [0u8; 4];
        let (mut next, mut available) = (buf.as_ptr(), buf.len());
        unsafe {
            assert!(!advance_cursor(&mut next, &mut available, &buf, 5));
            assert_eq!((next, available), (buf.as_ptr(), 4));
            assert!(advance_cursor(&mut next, &mut available, &buf, 3));
            assert_eq!((next, available), (buf.as_ptr().wrapping_add(3), 1));
        }
    }
}
