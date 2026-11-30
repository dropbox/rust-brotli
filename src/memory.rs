//! Allocator types and checked allocation for Brotli.

extern crate alloc_no_stdlib as alloc;

pub use self::alloc::{
    AllocatedStackMemory, Allocator, SliceWrapper, SliceWrapperMut, StackAllocator,
};

#[cfg(test)]
pub(crate) use self::alloc::{
    bzero, declare_stack_allocator_struct, define_allocator_memory_pool,
    define_stack_allocator_traits, static_array,
};

/// Wraps an allocator that returns the requested buffer or an empty buffer on failure.
pub struct CheckedAllocator<A>(pub A);

impl<A> CheckedAllocator<A> {
    /// Returns a buffer with at least `len` elements, or `None` on failure.
    /// A zero-length request succeeds with an empty buffer without calling the allocator.
    pub fn try_alloc_cell<T>(&mut self, len: usize) -> Option<A::AllocatedMemory>
    where
        A: Allocator<T>,
    {
        try_alloc_cell(&mut self.0, len)
    }

    /// Returns a nonempty buffer to the allocator that allocated it.
    pub fn free_cell<T>(&mut self, memory: A::AllocatedMemory)
    where
        A: Allocator<T>,
    {
        if !memory.slice().is_empty() {
            self.0.free_cell(memory);
        }
    }
}

// Convert the raw allocator's empty sentinel into an Option here.
#[allow(clippy::disallowed_methods)]
pub(crate) fn try_alloc_cell<T, A: Allocator<T>>(
    alloc: &mut A,
    len: usize,
) -> Option<A::AllocatedMemory> {
    if len == 0 {
        return Some(alloc_default::<T, A>());
    }
    let memory = alloc.alloc_cell(len);
    if memory.slice().len() < len {
        // Hand a short buffer back so pooled allocators do not lose it.
        if !memory.slice().is_empty() {
            alloc.free_cell(memory);
        }
        return None;
    }
    Some(memory)
}

// The entire allocation represents the copied data, so its length must match.
pub(crate) fn try_copy_slice<T: Copy, A: Allocator<T>>(
    alloc: &mut A,
    data: &[T],
) -> Option<A::AllocatedMemory> {
    let mut memory = try_alloc_cell(alloc, data.len())?;
    if memory.slice().len() != data.len() {
        alloc.free_cell(memory);
        return None;
    }
    memory.slice_mut().copy_from_slice(data);
    Some(memory)
}

pub(crate) fn alloc_default<T, A: Allocator<T>>() -> A::AllocatedMemory {
    A::AllocatedMemory::default()
}

pub(crate) fn allocate<T, A: Allocator<T>>(alloc: &mut A, len: usize) -> A::AllocatedMemory {
    try_alloc_cell(alloc, len).expect("failed to allocate Brotli buffer")
}

pub(crate) fn alloc_if<T, A: Allocator<T>>(
    condition: bool,
    alloc: &mut A,
    len: usize,
) -> A::AllocatedMemory {
    if condition {
        allocate(alloc, len)
    } else {
        alloc_default::<T, A>()
    }
}

#[cfg(test)]
mod tests {
    use super::{AllocatedStackMemory, Allocator, CheckedAllocator, SliceWrapper};

    struct TestAllocator<'a>(&'a mut [u8]);

    impl<'a> Allocator<u8> for TestAllocator<'a> {
        type AllocatedMemory = AllocatedStackMemory<'a, u8>;

        fn alloc_cell(&mut self, len: usize) -> Self::AllocatedMemory {
            assert_ne!(len, 0);
            if self.0.len() == len {
                AllocatedStackMemory {
                    mem: core::mem::take(&mut self.0),
                }
            } else {
                Self::AllocatedMemory::default()
            }
        }

        fn free_cell(&mut self, memory: Self::AllocatedMemory) {
            assert!(!memory.slice().is_empty());
            self.0 = memory.mem;
        }
    }

    #[test]
    fn checked_allocation_handles_empty_requests_and_failures() {
        let mut backing = [0; 4];
        let mut alloc = CheckedAllocator(TestAllocator(&mut backing));
        let empty = alloc.try_alloc_cell(0).unwrap();
        assert!(empty.slice().is_empty());
        alloc.free_cell(empty);

        assert!(alloc.try_alloc_cell(5).is_none());
        let memory = alloc.try_alloc_cell(4).unwrap();
        assert_eq!(memory.slice().len(), 4);
        assert!(alloc.try_alloc_cell(4).is_none());
        alloc.free_cell(memory);
        assert!(alloc.try_alloc_cell(4).is_some());
    }
}
