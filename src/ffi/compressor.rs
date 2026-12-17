#![cfg(not(feature = "safe"))]

use core;
#[cfg(all(feature = "std", not(feature = "pass-through-ffi-panics")))]
use std::io::Write;
#[cfg(feature = "std")]
use std::panic;
#[cfg(all(feature = "std", not(feature = "pass-through-ffi-panics")))]
use std::{io, thread};

use brotli_decompressor::ffi::alloc_util;
use brotli_decompressor::ffi::alloc_util::SubclassableAllocator;
use brotli_decompressor::ffi::interface::{
    brotli_alloc_func, brotli_free_func, c_void, CAllocator,
};

use super::alloc_util::BrotliSubclassableAllocator;
use super::raw_slice::{
    advance_cursor, advance_cursor_mut, byte_ranges_overlap, checked_slice, checked_slice_mut,
    stream_buffers,
};
use crate::enc::encode::BrotliEncoderDestroyInstance as InternalBrotliEncoderDestroyInstance;
use crate::enc::encode::BrotliEncoderStateStruct;

#[repr(C)]
pub enum BrotliEncoderOperation {
    BROTLI_OPERATION_PROCESS = 0,
    BROTLI_OPERATION_FLUSH = 1,
    BROTLI_OPERATION_FINISH = 2,
    BROTLI_OPERATION_EMIT_METADATA = 3,
}

#[repr(C)]
pub enum BrotliEncoderMode {
    BROTLI_MODE_GENERIC = 0,
    BROTLI_MODE_TEXT = 1,
    BROTLI_MODE_FONT = 2,
    BROTLI_MODE_FORCE_LSB_PRIOR = 3,
    BROTLI_MODE_FORCE_MSB_PRIOR = 4,
    BROTLI_MODE_FORCE_UTF8_PRIOR = 5,
    BROTLI_MODE_FORCE_SIGNED_PRIOR = 6,
}

#[repr(C)]
pub struct BrotliEncoderState {
    pub custom_allocator: CAllocator,
    pub compressor: BrotliEncoderStateStruct<BrotliSubclassableAllocator>,
}

#[cfg(not(feature = "std"))]
fn brotli_new_compressor_without_custom_alloc(
    _to_box: BrotliEncoderState,
) -> *mut BrotliEncoderState {
    panic!("Must supply allocators if calling divans when compiled without features=std");
}

#[cfg(feature = "std")]
fn brotli_new_compressor_without_custom_alloc(
    to_box: BrotliEncoderState,
) -> *mut BrotliEncoderState {
    alloc_util::Box::<BrotliEncoderState>::into_raw(alloc_util::Box::<BrotliEncoderState>::new(
        to_box,
    ))
}
#[cfg(feature = "std")]
unsafe fn free_compressor_no_custom_alloc(state_ptr: *mut BrotliEncoderState) {
    let _state = alloc_util::Box::from_raw(state_ptr);
}

#[cfg(not(feature = "std"))]
unsafe fn free_compressor_no_custom_alloc(_state_ptr: *mut BrotliEncoderState) {
    unreachable!();
}

#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderCreateInstance(
    alloc_func: brotli_alloc_func,
    free_func: brotli_free_func,
    opaque: *mut c_void,
) -> *mut BrotliEncoderState {
    // The C API requires these callbacks to be supplied as a pair. With only
    // free_func set, the state and BrotliEncoderMallocU8/MallocUsize would use
    // the Rust allocator while BrotliEncoderFreeU8/FreeUsize pass the pointers
    // to free_func, so reject the pair up front as the decoder does.
    if alloc_func.is_some() != free_func.is_some() {
        return core::ptr::null_mut();
    }
    catch_panic_cstate(|| {
        let allocators = CAllocator {
            alloc_func,
            free_func,
            opaque,
        };
        let to_box = BrotliEncoderState {
            custom_allocator: allocators.clone(),
            compressor: BrotliEncoderStateStruct::new(BrotliSubclassableAllocator::new(
                SubclassableAllocator::new(allocators.clone()),
            )),
        };
        if let Some(alloc) = alloc_func {
            let ptr = alloc(
                allocators.opaque,
                core::mem::size_of::<BrotliEncoderState>(),
            );
            if ptr.is_null() {
                return core::ptr::null_mut();
            }
            let brotli_decoder_state_ptr = ptr.cast::<BrotliEncoderState>();
            core::ptr::write(brotli_decoder_state_ptr, to_box);
            brotli_decoder_state_ptr
        } else {
            brotli_new_compressor_without_custom_alloc(to_box)
        }
    })
    .unwrap_or_else(|err| {
        error_print(err);
        core::ptr::null_mut()
    })
}

// The encoder entry points that take an enum by value come in pairs. The pub
// function keeps its typed signature for Rust callers, who can only pass a
// declared variant. The exported C symbol is the private C-prefixed function,
// which takes the value as a plain integer and checks it, so a value from C
// that isn't a declared variant never forms an invalid enum discriminant.
pub unsafe extern "C" fn BrotliEncoderSetParameter(
    state_ptr: *mut BrotliEncoderState,
    param: ::enc::encode::BrotliEncoderParameter,
    value: u32,
) -> i32 {
    CBrotliEncoderSetParameter(state_ptr, param as u32, value)
}

#[export_name = "BrotliEncoderSetParameter"]
unsafe extern "C" fn CBrotliEncoderSetParameter(
    state_ptr: *mut BrotliEncoderState,
    param: u32,
    value: u32,
) -> i32 {
    if (*state_ptr).compressor.set_parameter_u32(param, value) {
        1
    } else {
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderDestroyInstance(state_ptr: *mut BrotliEncoderState) {
    if state_ptr.is_null() {
        return;
    }
    InternalBrotliEncoderDestroyInstance(&mut (*state_ptr).compressor);
    if (*state_ptr).custom_allocator.alloc_func.is_some() {
        if let Some(free_fn) = (*state_ptr).custom_allocator.free_func {
            let _to_free = core::ptr::read(state_ptr);
            let ptr = state_ptr.cast::<c_void>();
            free_fn((*state_ptr).custom_allocator.opaque, ptr);
        }
    } else {
        free_compressor_no_custom_alloc(state_ptr);
    }
}
#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderIsFinished(state_ptr: *mut BrotliEncoderState) -> i32 {
    if (*state_ptr).compressor.is_finished() {
        1
    } else {
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderHasMoreOutput(state_ptr: *mut BrotliEncoderState) -> i32 {
    if (*state_ptr).compressor.has_more_output() {
        1
    } else {
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderSetCustomDictionary(
    state_ptr: *mut BrotliEncoderState,
    size: usize,
    dict: *const u8,
) {
    if let Err(panic_err) = catch_panic(|| {
        let dict_slice = match checked_slice(dict, size) {
            Some(dict_slice) => dict_slice,
            None => return 0,
        };
        (*state_ptr)
            .compressor
            .set_custom_dictionary(size, dict_slice);
        0
    }) {
        error_print(panic_err);
    }
}

#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderTakeOutput(
    state_ptr: *mut BrotliEncoderState,
    size: *mut usize,
) -> *const u8 {
    (*state_ptr).compressor.take_output(&mut *size).as_ptr()
}
#[no_mangle]
pub extern "C" fn BrotliEncoderVersion() -> u32 {
    ::enc::encode::BrotliEncoderVersion()
}
#[no_mangle]
pub extern "C" fn BrotliEncoderMaxCompressedSize(input_size: usize) -> usize {
    ::enc::encode::BrotliEncoderMaxCompressedSize(input_size)
}
pub unsafe extern "C" fn BrotliEncoderCompress(
    quality: i32,
    lgwin: i32,
    mode: BrotliEncoderMode,
    input_size: usize,
    input_buffer: *const u8,
    encoded_size: *mut usize,
    encoded_buffer: *mut u8,
) -> i32 {
    CBrotliEncoderCompress(
        quality,
        lgwin,
        mode as u32,
        input_size,
        input_buffer,
        encoded_size,
        encoded_buffer,
    )
}

#[export_name = "BrotliEncoderCompress"]
unsafe extern "C" fn CBrotliEncoderCompress(
    quality: i32,
    lgwin: i32,
    mode: u32,
    input_size: usize,
    input_buffer: *const u8,
    encoded_size: *mut usize,
    encoded_buffer: *mut u8,
) -> i32 {
    if encoded_size.is_null() {
        return 0;
    }
    catch_panic(|| {
        // The input must not overlap the output: a shared slice may not alias a mutable one.
        let buffers =
            if byte_ranges_overlap(input_buffer, input_size, encoded_buffer, *encoded_size) {
                None
            } else {
                checked_slice(input_buffer, input_size)
                    .zip(checked_slice_mut(encoded_buffer, *encoded_size))
            };
        let (input_buf, encoded_buf) = match buffers {
            Some(buffers) => buffers,
            None => {
                *encoded_size = 0;
                return 0;
            }
        };
        let allocators = CAllocator {
            alloc_func: None,
            free_func: None,
            opaque: core::ptr::null_mut(),
        };
        // `mode` arrives as a plain C int; match it rather than forming a
        // `BrotliEncoderMode` from it, so an out-of-range value cannot become an
        // invalid enum discriminant. Unknown modes fall back to generic, as the
        // parameter setter already does.
        use self::BrotliEncoderMode::*;
        use enc::backward_references::BrotliEncoderMode as InternalMode;
        let translated_mode = match mode {
            x if x == BROTLI_MODE_GENERIC as u32 => InternalMode::BROTLI_MODE_GENERIC,
            x if x == BROTLI_MODE_TEXT as u32 => InternalMode::BROTLI_MODE_TEXT,
            x if x == BROTLI_MODE_FONT as u32 => InternalMode::BROTLI_MODE_FONT,
            x if x == BROTLI_MODE_FORCE_LSB_PRIOR as u32 => InternalMode::BROTLI_FORCE_LSB_PRIOR,
            x if x == BROTLI_MODE_FORCE_MSB_PRIOR as u32 => InternalMode::BROTLI_FORCE_MSB_PRIOR,
            x if x == BROTLI_MODE_FORCE_UTF8_PRIOR as u32 => InternalMode::BROTLI_FORCE_UTF8_PRIOR,
            x if x == BROTLI_MODE_FORCE_SIGNED_PRIOR as u32 => {
                InternalMode::BROTLI_FORCE_SIGNED_PRIOR
            }
            _ => InternalMode::BROTLI_MODE_GENERIC,
        };
        let mut m8 =
            BrotliSubclassableAllocator::new(SubclassableAllocator::new(allocators.clone()));
        let empty_m8 =
            BrotliSubclassableAllocator::new(SubclassableAllocator::new(allocators.clone()));

        crate::enc::encode::encoder_compress(
            empty_m8,
            &mut m8,
            quality,
            lgwin,
            translated_mode,
            input_size,
            input_buf,
            &mut *encoded_size,
            encoded_buf,
            &mut |_a, _b, _c, _d| (),
        )
        .into()
    })
    .unwrap_or_else(|panic_err| {
        error_print(panic_err);
        *encoded_size = 0;
        0
    })
}

pub unsafe extern "C" fn BrotliEncoderCompressStreaming(
    state_ptr: *mut BrotliEncoderState,
    op: BrotliEncoderOperation,
    available_in: *mut usize,
    input_buf: *const u8,
    available_out: *mut usize,
    output_buf: *mut u8,
) -> i32 {
    CBrotliEncoderCompressStreaming(
        state_ptr,
        op as u32,
        available_in,
        input_buf,
        available_out,
        output_buf,
    )
}

#[export_name = "BrotliEncoderCompressStreaming"]
unsafe extern "C" fn CBrotliEncoderCompressStreaming(
    state_ptr: *mut BrotliEncoderState,
    op: u32,
    available_in: *mut usize,
    mut input_buf: *const u8,
    available_out: *mut usize,
    mut output_buf: *mut u8,
) -> i32 {
    CBrotliEncoderCompressStream(
        state_ptr,
        op,
        available_in,
        &mut input_buf,
        available_out,
        &mut output_buf,
        core::ptr::null_mut(),
    )
}

pub unsafe extern "C" fn BrotliEncoderCompressStream(
    state_ptr: *mut BrotliEncoderState,
    op: BrotliEncoderOperation,
    available_in: *mut usize,
    input_buf_ptr: *mut *const u8,
    available_out: *mut usize,
    output_buf_ptr: *mut *mut u8,
    total_out: *mut usize,
) -> i32 {
    CBrotliEncoderCompressStream(
        state_ptr,
        op as u32,
        available_in,
        input_buf_ptr,
        available_out,
        output_buf_ptr,
        total_out,
    )
}

#[export_name = "BrotliEncoderCompressStream"]
unsafe extern "C" fn CBrotliEncoderCompressStream(
    state_ptr: *mut BrotliEncoderState,
    op: u32,
    available_in: *mut usize,
    input_buf_ptr: *mut *const u8,
    available_out: *mut usize,
    output_buf_ptr: *mut *mut u8,
    total_out: *mut usize,
) -> i32 {
    if state_ptr.is_null() {
        return 0;
    }
    catch_panic(|| {
        let mut input_offset = 0usize;
        let mut output_offset = 0usize;
        let result;
        // `op` arrives as a plain C int; match it rather than forming a
        // `BrotliEncoderOperation` from it, so an out-of-range value cannot
        // become an invalid enum discriminant. Unknown operations are rejected.
        use enc::encode::BrotliEncoderOperation as InternalOp;
        let translated_op = match op {
            0 => InternalOp::BROTLI_OPERATION_PROCESS,
            1 => InternalOp::BROTLI_OPERATION_FLUSH,
            2 => InternalOp::BROTLI_OPERATION_FINISH,
            3 => InternalOp::BROTLI_OPERATION_EMIT_METADATA,
            _ => return 0,
        };
        {
            let (input_buf, output_buf) =
                match stream_buffers(input_buf_ptr, available_in, output_buf_ptr, available_out) {
                    Some(buffers) => buffers,
                    None => return 0,
                };
            // The encoder keeps its own count of what is left; the caller's cursors are derived
            // below from the offsets instead, which slicing has bounds-checked.
            let mut encoder_available_in = input_buf.len();
            let mut encoder_available_out = output_buf.len();
            let total_out_before = (*state_ptr).compressor.total_out_;
            let mut to = Some(0);
            result = (*state_ptr).compressor.compress_stream(
                translated_op,
                &mut encoder_available_in,
                input_buf,
                &mut input_offset,
                &mut encoder_available_out,
                output_buf,
                &mut output_offset,
                &mut to,
                &mut |_a, _b, _c, _d| (),
            );
            debug_assert_eq!(encoder_available_in + input_offset, input_buf.len());
            debug_assert_eq!(encoder_available_out + output_offset, output_buf.len());
            if !total_out.is_null() && (*state_ptr).compressor.total_out_ != total_out_before {
                *total_out = to.unwrap_or(0);
            }
            if input_offset > input_buf.len()
                || !advance_cursor_mut(output_buf_ptr, available_out, output_buf, output_offset)
                || !advance_cursor(input_buf_ptr, available_in, input_buf, input_offset)
            {
                return 0;
            }
        }
        if result {
            1
        } else {
            0
        }
    })
    .unwrap_or_else(|panic_err| {
        error_print(panic_err);
        0
    })
}

#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderMallocU8(
    state_ptr: *mut BrotliEncoderState,
    size: usize,
) -> *mut u8 {
    if let Some(alloc_fn) = (*state_ptr).custom_allocator.alloc_func {
        alloc_fn((*state_ptr).custom_allocator.opaque, size).cast::<u8>()
    } else {
        alloc_util::alloc_stdlib(size)
    }
}

#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderFreeU8(
    state_ptr: *mut BrotliEncoderState,
    data: *mut u8,
    size: usize,
) {
    if let Some(free_fn) = (*state_ptr).custom_allocator.free_func {
        free_fn((*state_ptr).custom_allocator.opaque, data.cast::<c_void>());
    } else {
        alloc_util::free_stdlib(data, size);
    }
}

#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderMallocUsize(
    state_ptr: *mut BrotliEncoderState,
    size: usize,
) -> *mut usize {
    if let Some(alloc_fn) = (*state_ptr).custom_allocator.alloc_func {
        let alloc_size = match size.checked_mul(core::mem::size_of::<usize>()) {
            Some(alloc_size) => alloc_size,
            None => return core::ptr::null_mut(),
        };
        alloc_fn((*state_ptr).custom_allocator.opaque, alloc_size).cast::<usize>()
    } else {
        alloc_util::alloc_stdlib(size)
    }
}
#[no_mangle]
pub unsafe extern "C" fn BrotliEncoderFreeUsize(
    state_ptr: *mut BrotliEncoderState,
    data: *mut usize,
    size: usize,
) {
    if let Some(free_fn) = (*state_ptr).custom_allocator.free_func {
        free_fn((*state_ptr).custom_allocator.opaque, data.cast::<c_void>());
    } else {
        alloc_util::free_stdlib(data, size);
    }
}

#[cfg(all(feature = "std", not(feature = "pass-through-ffi-panics")))]
pub fn catch_panic<F: FnOnce() -> i32 + panic::UnwindSafe>(f: F) -> thread::Result<i32> {
    panic::catch_unwind(f)
}

#[cfg(all(feature = "std", not(feature = "pass-through-ffi-panics")))]
fn catch_panic_cstate<F: FnOnce() -> *mut BrotliEncoderState + panic::UnwindSafe>(
    f: F,
) -> thread::Result<*mut BrotliEncoderState> {
    panic::catch_unwind(f)
}

#[cfg(all(feature = "std", not(feature = "pass-through-ffi-panics")))]
fn error_print<Err: core::fmt::Debug>(err: Err) {
    let _ign = writeln!(&mut io::stderr(), "Internal Error {:?}", err);
}

// can't catch panics in a reliable way without std:: configure with panic=abort. These shouldn't happen
#[cfg(any(not(feature = "std"), feature = "pass-through-ffi-panics"))]
pub fn catch_panic<F: FnOnce() -> i32>(f: F) -> Result<i32, ()> {
    Ok(f())
}

#[cfg(any(not(feature = "std"), feature = "pass-through-ffi-panics"))]
fn catch_panic_cstate<F: FnOnce() -> *mut BrotliEncoderState>(
    f: F,
) -> Result<*mut BrotliEncoderState, ()> {
    Ok(f())
}

#[cfg(any(not(feature = "std"), feature = "pass-through-ffi-panics"))]
fn error_print<Err>(_err: Err) {}

#[cfg(test)]
mod test {
    use super::*;

    extern "C" fn failing_alloc(_opaque: *mut c_void, _size: usize) -> *mut c_void {
        core::ptr::null_mut()
    }

    extern "C" fn failing_free(_opaque: *mut c_void, _address: *mut c_void) {}

    #[test]
    fn test_create_instance_returns_null_on_allocator_failure() {
        let state = unsafe {
            BrotliEncoderCreateInstance(
                Some(failing_alloc),
                Some(failing_free),
                core::ptr::null_mut(),
            )
        };
        assert!(state.is_null());
    }

    // An operation value outside 0..=3 used to be turned into a
    // BrotliEncoderOperation by the caller-supplied int, forming an invalid
    // enum discriminant. It is now rejected instead.
    #[cfg(feature = "std")]
    #[test]
    fn test_compress_stream_rejects_out_of_range_operation() {
        unsafe {
            let state = BrotliEncoderCreateInstance(None, None, core::ptr::null_mut());
            assert!(!state.is_null());
            let input = [0u8; 0];
            let mut available_in = 0usize;
            let mut input_ptr = input.as_ptr();
            let mut output = [0u8; 64];
            let mut available_out = output.len();
            let mut output_ptr = output.as_mut_ptr();
            let ret = CBrotliEncoderCompressStream(
                state,
                4,
                &mut available_in,
                &mut input_ptr,
                &mut available_out,
                &mut output_ptr,
                core::ptr::null_mut(),
            );
            assert_eq!(ret, 0);
            BrotliEncoderDestroyInstance(state);
        }
    }

    // A selector that is not a recognized parameter must be rejected rather
    // than becoming an invalid BrotliEncoderParameter discriminant.
    #[cfg(feature = "std")]
    #[test]
    fn test_set_parameter_rejects_out_of_range_selector() {
        unsafe {
            let state = BrotliEncoderCreateInstance(None, None, core::ptr::null_mut());
            assert!(!state.is_null());
            assert_eq!(CBrotliEncoderSetParameter(state, 0xffff, 0), 0);
            assert_eq!(
                BrotliEncoderSetParameter(
                    state,
                    ::enc::encode::BrotliEncoderParameter::BROTLI_PARAM_QUALITY,
                    5,
                ),
                1
            );
            BrotliEncoderDestroyInstance(state);
        }
    }

    // A mode value outside 0..=6 used to form an invalid BrotliEncoderMode
    // discriminant. It now falls back to generic, like the parameter setter.
    #[cfg(feature = "std")]
    #[test]
    fn test_compress_out_of_range_mode_falls_back_to_generic() {
        unsafe {
            let input = [b'a'; 64];
            let mut encoded = [0u8; 128];
            let mut encoded_size = encoded.len();
            let ret = CBrotliEncoderCompress(
                5,
                22,
                99,
                input.len(),
                input.as_ptr(),
                &mut encoded_size,
                encoded.as_mut_ptr(),
            );
            assert_eq!(ret, 1);
            assert!(encoded_size > 0);
        }
    }

    // With only free_func set, BrotliEncoderMallocU8 used the Rust allocator
    // and BrotliEncoderFreeU8 then passed that pointer to free_func.
    #[test]
    fn test_create_instance_rejects_unpaired_allocators() {
        let state =
            unsafe { BrotliEncoderCreateInstance(None, Some(failing_free), core::ptr::null_mut()) };
        assert!(state.is_null());
        let state = unsafe {
            BrotliEncoderCreateInstance(Some(failing_alloc), None, core::ptr::null_mut())
        };
        assert!(state.is_null());
    }

    static ALLOC_CALLS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

    extern "C" fn counting_alloc(_opaque: *mut c_void, _size: usize) -> *mut c_void {
        ALLOC_CALLS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        core::ptr::null_mut()
    }

    // A count whose byte size does not fit in usize must fail without asking
    // the C allocator for the wrapped-around (tiny) size.
    #[test]
    fn test_malloc_usize_rejects_byte_count_overflow() {
        let allocators = CAllocator {
            alloc_func: Some(counting_alloc),
            free_func: Some(failing_free),
            opaque: core::ptr::null_mut(),
        };
        let mut state = BrotliEncoderState {
            custom_allocator: allocators.clone(),
            compressor: BrotliEncoderStateStruct::new(BrotliSubclassableAllocator::new(unsafe {
                SubclassableAllocator::new(allocators)
            })),
        };
        let calls_before = ALLOC_CALLS.load(core::sync::atomic::Ordering::SeqCst);
        let too_many = usize::MAX / core::mem::size_of::<usize>() + 1;
        let ptr = unsafe { BrotliEncoderMallocUsize(&mut state, too_many) };
        assert!(ptr.is_null());
        assert_eq!(
            ALLOC_CALLS.load(core::sync::atomic::Ordering::SeqCst),
            calls_before
        );
    }

    // A FINISH call after the stream is finished writes no output, and C
    // leaves *total_out as the caller set it.
    #[test]
    fn test_compress_stream_leaves_total_out_when_nothing_is_written() {
        let state = unsafe { BrotliEncoderCreateInstance(None, None, core::ptr::null_mut()) };
        let input = b"hello hello hello";
        let mut output = [0u8; 64];
        let (mut available_in, mut next_in) = (input.len(), input.as_ptr());
        let (mut available_out, mut next_out) = (output.len(), output.as_mut_ptr());
        let mut total_out = 0usize;
        unsafe {
            assert_eq!(
                BrotliEncoderCompressStream(
                    state,
                    BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
                    &mut available_in,
                    &mut next_in,
                    &mut available_out,
                    &mut next_out,
                    &mut total_out,
                ),
                1
            );
            assert_eq!(BrotliEncoderIsFinished(state), 1);
            let written = total_out;
            assert_eq!(
                BrotliEncoderCompressStream(
                    state,
                    BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
                    &mut available_in,
                    &mut next_in,
                    &mut available_out,
                    &mut next_out,
                    &mut total_out,
                ),
                1
            );
            assert_eq!(total_out, written);
            BrotliEncoderDestroyInstance(state);
        }
    }

    // A null buffer with a nonzero length used to reach slice::from_raw_parts, which is undefined
    // behavior and aborts debug builds before catch_unwind can run. It is now rejected, as the
    // decoder FFI does, as is an input that overlaps the output.
    #[cfg(feature = "std")]
    #[test]
    fn test_compress_rejects_invalid_buffers() {
        let mut buf = [b'a'; 128];
        unsafe {
            let mut encoded_size = 64;
            let ret = CBrotliEncoderCompress(
                5,
                22,
                0,
                64,
                core::ptr::null(),
                &mut encoded_size,
                buf.as_mut_ptr(),
            );
            assert_eq!((ret, encoded_size), (0, 0));
            encoded_size = 64;
            let ret = CBrotliEncoderCompress(
                5,
                22,
                0,
                64,
                buf.as_ptr(),
                &mut encoded_size,
                buf.as_mut_ptr().add(32),
            );
            assert_eq!((ret, encoded_size), (0, 0));

            let state = BrotliEncoderCreateInstance(None, None, core::ptr::null_mut());
            let mut input_ptr: *const u8 = core::ptr::null();
            let mut output_ptr = buf.as_mut_ptr().add(64);
            let (mut available_in, mut available_out) = (64usize, 64usize);
            for overlap in [false, true] {
                if overlap {
                    input_ptr = buf.as_ptr().add(32);
                }
                let ret = BrotliEncoderCompressStream(
                    state,
                    BrotliEncoderOperation::BROTLI_OPERATION_PROCESS,
                    &mut available_in,
                    &mut input_ptr,
                    &mut available_out,
                    &mut output_ptr,
                    core::ptr::null_mut(),
                );
                assert_eq!((ret, available_in, available_out), (0, 64, 64));
                assert_eq!(output_ptr, buf.as_mut_ptr().add(64));
            }
            BrotliEncoderDestroyInstance(state);
        }
    }

    // Each streaming call must move the caller's cursors by exactly what it consumed.
    #[cfg(feature = "std")]
    #[test]
    fn test_compress_stream_cursors_track_offsets() {
        let input: std::vec::Vec<u8> = (0..20000u32).map(|i| (i * 7 % 251) as u8).collect();
        for quality in [0u32, 1, 5, 11] {
            let mut compressed = std::vec::Vec::new();
            let mut consumed = 0;
            unsafe {
                let state = BrotliEncoderCreateInstance(None, None, core::ptr::null_mut());
                assert_eq!(CBrotliEncoderSetParameter(state, 1, quality), 1);
                while BrotliEncoderIsFinished(state) == 0 {
                    let chunk = &input[consumed..core::cmp::min(input.len(), consumed + 333)];
                    let op = if consumed + chunk.len() == input.len() {
                        2
                    } else {
                        0
                    };
                    let mut output = [0u8; 97];
                    let (mut available_in, mut next_in) = (chunk.len(), chunk.as_ptr());
                    let (mut available_out, mut next_out) = (output.len(), output.as_mut_ptr());
                    let ret = CBrotliEncoderCompressStream(
                        state,
                        op,
                        &mut available_in,
                        &mut next_in,
                        &mut available_out,
                        &mut next_out,
                        core::ptr::null_mut(),
                    );
                    assert_eq!(ret, 1);
                    let (used_in, used_out) = (chunk.len() - available_in, 97 - available_out);
                    if used_in != 0 {
                        assert_eq!(next_in, chunk.as_ptr().add(used_in));
                    }
                    if used_out != 0 {
                        assert_eq!(next_out, output.as_mut_ptr().add(used_out));
                    }
                    consumed += used_in;
                    compressed.extend_from_slice(&output[..used_out]);
                }
                BrotliEncoderDestroyInstance(state);
            }
            let mut decoded = std::vec::Vec::new();
            ::BrotliDecompress(&mut &compressed[..], &mut decoded).unwrap();
            assert_eq!(decoded, input);
        }
    }
}
