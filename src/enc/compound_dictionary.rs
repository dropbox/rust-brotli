use core::cmp::min;
#[cfg(feature = "std")]
use std::sync::Arc;

#[cfg(feature = "std")]
use alloc_stdlib::StandardAlloc;

use super::backward_references::hash_to_binary_tree::{BackwardMatch, BackwardMatchMut};
use super::backward_references::{
    BackwardReferencePenaltyUsingLastDistance, BackwardReferenceScore,
    BackwardReferenceScoreUsingLastDistance, H9Opts, HasherSearchResult,
};
use super::combined_alloc::BrotliAlloc;
use super::static_dict::FindMatchLengthWithLimit;
use crate::memory::{
    try_alloc_cell, try_copy_slice, AllocError, Allocator, SliceWrapper, SliceWrapperMut,
};

pub const SHARED_BROTLI_MAX_COMPOUND_DICTS: usize = 15;
#[cfg(target_pointer_width = "32")]
pub const MAX_PREPARED_DICTIONARY_SIZE: usize = 128 * 1024 * 1024;
#[cfg(not(target_pointer_width = "32"))]
pub const MAX_PREPARED_DICTIONARY_SIZE: usize = 1usize << 30;

const K_PREPARED_DICTIONARY_HASH_MUL_64_LONG: u64 = 0x1fe3_5a7b_d357_9bd3;
const EMPTY_HEAD: u16 = 0xffff;
const END_OF_CHAIN_FLAG: u32 = 0x8000_0000;
const OFFSET_MASK: u32 = 0x7fff_ffff;

#[inline(always)]
fn load_u64_le(data: &[u8]) -> u64 {
    u64::from_le_bytes([
        data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
    ])
}

#[inline(always)]
fn free_if_nonempty<T, Alloc: Allocator<T>>(alloc: &mut Alloc, mem: Alloc::AllocatedMemory) {
    if !mem.slice().is_empty() {
        alloc.free_cell(mem);
    }
}

/// A pre-indexed raw LZ77 prefix dictionary that can be attached to one or more
/// encoders alongside the built-in static dictionary and `BROTLI_PARAM_STREAM_OFFSET`.
pub struct PreparedDictionary<Alloc: Allocator<u8> + Allocator<u16> + Allocator<u32>> {
    source: <Alloc as Allocator<u8>>::AllocatedMemory,
    slot_offsets: <Alloc as Allocator<u32>>::AllocatedMemory,
    heads: <Alloc as Allocator<u16>>::AllocatedMemory,
    items: <Alloc as Allocator<u32>>::AllocatedMemory,
    hash_bits: u32,
    bucket_bits: u32,
    slot_bits: u32,
}

#[cfg(feature = "std")]
pub type StandardPreparedDictionary = PreparedDictionary<StandardAlloc>;

#[derive(Copy, Clone)]
pub(crate) struct PreparedDictionaryView<'a> {
    source: &'a [u8],
    slot_offsets: &'a [u32],
    heads: &'a [u16],
    items: &'a [u32],
    hash_bits: u32,
    bucket_bits: u32,
    slot_bits: u32,
}

impl<'a> PreparedDictionaryView<'a> {
    const fn empty() -> Self {
        PreparedDictionaryView {
            source: &[],
            slot_offsets: &[],
            heads: &[],
            items: &[],
            hash_bits: 40,
            bucket_bits: 17,
            slot_bits: 7,
        }
    }

    #[inline(always)]
    fn find_match(
        &self,
        data: &[u8],
        ring_buffer_mask: usize,
        distance_cache: &[i32],
        cur_ix: usize,
        max_length: usize,
        distance_offset: usize,
        max_distance: usize,
        opts: H9Opts,
        out: &mut HasherSearchResult,
    ) -> bool {
        let source_size = self.source.len();
        if source_size == 0 || max_length < 2 {
            return false;
        }
        let boundary = distance_offset.wrapping_sub(source_size);
        let cur_ix_masked = cur_ix & ring_buffer_mask;
        let mut best_score = out.score;
        let mut best_len = out.len;
        let mut found = false;

        for (i, &cached) in distance_cache.iter().take(4).enumerate() {
            let distance = cached as usize;
            if distance <= boundary || distance > distance_offset {
                continue;
            }
            let offset = distance_offset - distance;
            let limit = min(source_size - offset, max_length);
            let len =
                FindMatchLengthWithLimit(&self.source[offset..], &data[cur_ix_masked..], limit);
            if len >= 2 {
                let mut score = BackwardReferenceScoreUsingLastDistance(len, opts);
                if best_score < score {
                    if i != 0 {
                        score = score.wrapping_sub(BackwardReferencePenaltyUsingLastDistance(i));
                    }
                    if best_score < score {
                        best_score = score;
                        if len > best_len {
                            best_len = len;
                        }
                        out.len = len;
                        out.len_x_code = 0;
                        out.distance = distance;
                        out.score = best_score;
                        found = true;
                    }
                }
            }
        }

        if self.heads.is_empty()
            || self.items.is_empty()
            || cur_ix_masked.wrapping_add(8) > data.len()
        {
            return found;
        }

        let hash_shift = 64u32 - self.bucket_bits;
        let slot_mask = (!0u32 >> (32u32 - self.slot_bits)) as usize;
        let hash_mask = !0u64 >> (64u32 - self.hash_bits);

        let h = (load_u64_le(&data[cur_ix_masked..]) & hash_mask)
            .wrapping_mul(K_PREPARED_DICTIONARY_HASH_MUL_64_LONG);
        let key = (h >> hash_shift) as usize;
        let slot = key & slot_mask;
        let head = self.heads[key];
        if head == EMPTY_HEAD {
            return found;
        }

        let mut chain_idx = (self.slot_offsets[slot] as usize).wrapping_add(head as usize);
        loop {
            let item = self.items[chain_idx];
            chain_idx += 1;
            let offset = (item & OFFSET_MASK) as usize;
            let is_last = (item & END_OF_CHAIN_FLAG) != 0;
            let distance = distance_offset - offset;
            let limit = min(source_size - offset, max_length);
            if distance <= max_distance
                && cur_ix_masked.wrapping_add(best_len) <= ring_buffer_mask
                && best_len < limit
                && data[cur_ix_masked.wrapping_add(best_len)] == self.source[offset + best_len]
            {
                let len =
                    FindMatchLengthWithLimit(&self.source[offset..], &data[cur_ix_masked..], limit);
                if len >= 4 {
                    let score = BackwardReferenceScore(len, distance, opts);
                    if best_score < score {
                        best_score = score;
                        best_len = len;
                        out.len = best_len;
                        out.len_x_code = 0;
                        out.distance = distance;
                        out.score = best_score;
                        found = true;
                    }
                }
            }
            if is_last {
                break;
            }
        }
        found
    }

    #[inline(always)]
    fn find_all_matches(
        &self,
        data: &[u8],
        ring_buffer_mask: usize,
        cur_ix: usize,
        min_length: usize,
        max_length: usize,
        distance_offset: usize,
        max_distance: usize,
        matches: &mut [u64],
        match_limit: usize,
    ) -> usize {
        let source_size = self.source.len();
        let cur_ix_masked = cur_ix & ring_buffer_mask;
        if source_size == 0
            || match_limit == 0
            || self.heads.is_empty()
            || self.items.is_empty()
            || cur_ix_masked.wrapping_add(8) > data.len()
        {
            return 0;
        }

        let hash_shift = 64u32 - self.bucket_bits;
        let slot_mask = (!0u32 >> (32u32 - self.slot_bits)) as usize;
        let hash_mask = !0u64 >> (64u32 - self.hash_bits);

        let h = (load_u64_le(&data[cur_ix_masked..]) & hash_mask)
            .wrapping_mul(K_PREPARED_DICTIONARY_HASH_MUL_64_LONG);
        let key = (h >> hash_shift) as usize;
        let slot = key & slot_mask;
        let head = self.heads[key];
        if head == EMPTY_HEAD {
            return 0;
        }

        let mut best_len = min_length;
        let mut found = 0usize;
        let mut chain_idx = (self.slot_offsets[slot] as usize).wrapping_add(head as usize);
        loop {
            let item = self.items[chain_idx];
            chain_idx += 1;
            let offset = (item & OFFSET_MASK) as usize;
            let is_last = (item & END_OF_CHAIN_FLAG) != 0;
            let distance = distance_offset - offset;
            let limit = min(source_size - offset, max_length);
            if distance <= max_distance
                && cur_ix_masked.wrapping_add(best_len) <= ring_buffer_mask
                && best_len < limit
                && data[cur_ix_masked.wrapping_add(best_len)] == self.source[offset + best_len]
            {
                let len =
                    FindMatchLengthWithLimit(&self.source[offset..], &data[cur_ix_masked..], limit);
                if len > best_len {
                    best_len = len;
                    BackwardMatchMut(&mut matches[found]).init(distance, len);
                    found += 1;
                    if found == match_limit {
                        break;
                    }
                }
            }
            if is_last {
                break;
            }
        }
        found
    }
}

impl<Alloc: Allocator<u8> + Allocator<u16> + Allocator<u32>> PreparedDictionary<Alloc> {
    /// Builds a read-only prepared dictionary from raw prefix bytes using `alloc`.
    /// Returns `Err(AllocError)` on allocation failure or if
    /// `source.len() > MAX_PREPARED_DICTIONARY_SIZE`.
    pub fn try_new(alloc: &mut Alloc, source: &[u8]) -> Result<Self, AllocError> {
        let source_size = source.len();
        if source_size > MAX_PREPARED_DICTIONARY_SIZE {
            return Err(AllocError);
        }
        let mut bucket_bits: u32 = 17;
        let mut slot_bits: u32 = 7;
        let hash_bits: u32 = 40;
        let bucket_limit: u16 = 32;
        let mut volume: usize = 16usize << bucket_bits;
        while volume < source_size && bucket_bits < 22 {
            bucket_bits += 1;
            slot_bits += 1;
            volume <<= 1;
        }

        let num_slots = 1usize << slot_bits;
        let num_buckets = 1usize << bucket_bits;
        let hash_shift = 64u32 - bucket_bits;
        let hash_mask = !0u64 >> (64u32 - hash_bits);
        let slot_mask = num_slots - 1;

        let mut slot_size = <Alloc as Allocator<u32>>::AllocatedMemory::default();
        let mut slot_limit = <Alloc as Allocator<u32>>::AllocatedMemory::default();
        let mut num = <Alloc as Allocator<u16>>::AllocatedMemory::default();
        let mut bucket_heads = <Alloc as Allocator<u32>>::AllocatedMemory::default();
        let mut next_bucket = <Alloc as Allocator<u32>>::AllocatedMemory::default();
        let mut source_copy = <Alloc as Allocator<u8>>::AllocatedMemory::default();
        let mut slot_offsets = <Alloc as Allocator<u32>>::AllocatedMemory::default();
        let mut heads = <Alloc as Allocator<u16>>::AllocatedMemory::default();
        let mut items = <Alloc as Allocator<u32>>::AllocatedMemory::default();

        let build_result = (|| -> Result<(), AllocError> {
            slot_size = try_alloc_cell::<u32, _>(alloc, num_slots)?;
            slot_limit = try_alloc_cell::<u32, _>(alloc, num_slots)?;
            num = try_alloc_cell::<u16, _>(alloc, num_buckets)?;
            bucket_heads = try_alloc_cell::<u32, _>(alloc, num_buckets)?;
            next_bucket = try_alloc_cell::<u32, _>(alloc, source_size)?;

            for item in num.slice_mut().iter_mut() {
                *item = 0;
            }

            // Step 1: build full hash chains over source.
            {
                let num_slice = num.slice_mut();
                let bucket_heads_slice = bucket_heads.slice_mut();
                let next_bucket_slice = next_bucket.slice_mut();
                let limit = source_size.saturating_sub(7);
                for i in 0..limit {
                    let h = (load_u64_le(&source[i..]) & hash_mask)
                        .wrapping_mul(K_PREPARED_DICTIONARY_HASH_MUL_64_LONG);
                    let key = (h >> hash_shift) as usize;
                    let mut count = num_slice[key];
                    next_bucket_slice[i] = if count == 0 {
                        u32::MAX
                    } else {
                        bucket_heads_slice[key]
                    };
                    bucket_heads_slice[key] = i as u32;
                    count = count.saturating_add(1);
                    if count > bucket_limit {
                        count = bucket_limit;
                    }
                    num_slice[key] = count;
                }
            }

            // Step 2: compute per-slot bucket limits so each slot fits in u16 offsets.
            let mut total_items: usize = 0;
            {
                let num_slice = num.slice();
                let slot_size_slice = slot_size.slice_mut();
                let slot_limit_slice = slot_limit.slice_mut();
                for i in 0..num_slots {
                    slot_limit_slice[i] = u32::from(bucket_limit);
                    loop {
                        let limit = slot_limit_slice[i];
                        let mut count: u32 = 0;
                        let mut overflow = false;
                        let mut j = i;
                        while j < num_buckets {
                            let mut size = u32::from(num_slice[j]);
                            if count >= u32::from(EMPTY_HEAD) {
                                overflow = true;
                                break;
                            }
                            if size > limit {
                                size = limit;
                            }
                            count += size;
                            j += num_slots;
                        }
                        if !overflow {
                            slot_size_slice[i] = count;
                            total_items += count as usize;
                            break;
                        }
                        slot_limit_slice[i] -= 1;
                    }
                }
            }

            // Step 3: allocate permanent slim tables and transfer chains.
            source_copy = try_copy_slice(alloc, source)?;
            slot_offsets = try_alloc_cell::<u32, _>(alloc, num_slots)?;
            heads = try_alloc_cell::<u16, _>(alloc, num_buckets)?;
            items = try_alloc_cell::<u32, _>(alloc, total_items)?;

            {
                let slot_size_slice = slot_size.slice_mut();
                let slot_limit_slice = slot_limit.slice();
                let slot_offsets_slice = slot_offsets.slice_mut();
                let num_slice = num.slice();
                let bucket_heads_slice = bucket_heads.slice();
                let next_bucket_slice = next_bucket.slice();
                let heads_slice = heads.slice_mut();
                let items_slice = items.slice_mut();

                let mut running_offset: u32 = 0;
                for i in 0..num_slots {
                    slot_offsets_slice[i] = running_offset;
                    running_offset += slot_size_slice[i];
                    slot_size_slice[i] = 0;
                }
                for i in 0..num_buckets {
                    let slot = i & slot_mask;
                    let mut count = u32::from(num_slice[i]);
                    if count > slot_limit_slice[slot] {
                        count = slot_limit_slice[slot];
                    }
                    if count == 0 {
                        heads_slice[i] = EMPTY_HEAD;
                        continue;
                    }
                    let local_cursor = slot_size_slice[slot];
                    heads_slice[i] = local_cursor as u16;
                    let mut cursor = (slot_offsets_slice[slot] + local_cursor) as usize;
                    slot_size_slice[slot] = local_cursor + count;
                    let mut pos = bucket_heads_slice[i];
                    for _ in 0..count {
                        items_slice[cursor] = pos;
                        cursor += 1;
                        pos = next_bucket_slice[pos as usize];
                    }
                    items_slice[cursor - 1] |= END_OF_CHAIN_FLAG;
                }
            }

            Ok(())
        })();

        free_if_nonempty::<u32, _>(alloc, next_bucket);
        free_if_nonempty::<u32, _>(alloc, bucket_heads);
        free_if_nonempty::<u16, _>(alloc, num);
        free_if_nonempty::<u32, _>(alloc, slot_limit);
        free_if_nonempty::<u32, _>(alloc, slot_size);

        if let Err(err) = build_result {
            free_if_nonempty::<u32, _>(alloc, items);
            free_if_nonempty::<u16, _>(alloc, heads);
            free_if_nonempty::<u32, _>(alloc, slot_offsets);
            free_if_nonempty::<u8, _>(alloc, source_copy);
            return Err(err);
        }

        Ok(PreparedDictionary {
            source: source_copy,
            slot_offsets,
            heads,
            items,
            hash_bits,
            bucket_bits,
            slot_bits,
        })
    }

    pub fn source_size(&self) -> usize {
        self.source.slice().len()
    }

    pub fn free(&mut self, alloc: &mut Alloc) {
        free_if_nonempty::<u8, _>(alloc, core::mem::take(&mut self.source));
        free_if_nonempty::<u32, _>(alloc, core::mem::take(&mut self.slot_offsets));
        free_if_nonempty::<u16, _>(alloc, core::mem::take(&mut self.heads));
        free_if_nonempty::<u32, _>(alloc, core::mem::take(&mut self.items));
    }

    pub(crate) fn as_view(&self) -> PreparedDictionaryView<'_> {
        PreparedDictionaryView {
            source: self.source.slice(),
            slot_offsets: self.slot_offsets.slice(),
            heads: self.heads.slice(),
            items: self.items.slice(),
            hash_bits: self.hash_bits,
            bucket_bits: self.bucket_bits,
            slot_bits: self.slot_bits,
        }
    }
}

#[cfg(feature = "std")]
impl StandardPreparedDictionary {
    /// Prepares a read-only dictionary backed by `StandardAlloc`.
    /// Wrap in `Arc::new(...)` to share across concurrent encoders without copying.
    pub fn new(source: &[u8]) -> Result<Self, AllocError> {
        let mut alloc = StandardAlloc::default();
        Self::try_new(&mut alloc, source)
    }
}

pub(crate) struct CompoundDictionaryView<'a> {
    num_chunks: usize,
    total_size: usize,
    chunks: [PreparedDictionaryView<'a>; SHARED_BROTLI_MAX_COMPOUND_DICTS],
    chunk_offsets: [usize; SHARED_BROTLI_MAX_COMPOUND_DICTS + 1],
}

impl<'a> CompoundDictionaryView<'a> {
    pub(crate) const fn empty() -> Self {
        CompoundDictionaryView {
            num_chunks: 0,
            total_size: 0,
            chunks: [PreparedDictionaryView::empty(); SHARED_BROTLI_MAX_COMPOUND_DICTS],
            chunk_offsets: [0; SHARED_BROTLI_MAX_COMPOUND_DICTS + 1],
        }
    }

    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.num_chunks == 0
    }

    #[inline(always)]
    pub(crate) fn total_size(&self) -> usize {
        self.total_size
    }

    #[inline(always)]
    pub(crate) fn num_chunks(&self) -> usize {
        self.num_chunks
    }

    #[inline(always)]
    pub(crate) fn chunk_source(&self, index: usize) -> &'a [u8] {
        self.chunks[index].source
    }

    /// Maps a byte offset `address < self.total_size()` into `(chunk_index, offset_in_chunk)`.
    #[inline(always)]
    pub(crate) fn locate(&self, address: usize) -> (usize, usize) {
        let mut index = 0usize;
        while index + 1 < self.num_chunks && address >= self.chunk_offsets[index + 1] {
            index += 1;
        }
        (index, address - self.chunk_offsets[index])
    }

    #[inline(always)]
    pub(crate) fn lookup_match(
        &self,
        data: &[u8],
        ring_buffer_mask: usize,
        distance_cache: &[i32],
        cur_ix: usize,
        max_length: usize,
        max_ring_buffer_distance: usize,
        max_distance: usize,
        opts: H9Opts,
        sr: &mut HasherSearchResult,
    ) -> bool {
        let base_offset = max_ring_buffer_distance.wrapping_add(self.total_size);
        let mut found = false;
        for d in 0..self.num_chunks {
            if self.chunks[d].find_match(
                data,
                ring_buffer_mask,
                distance_cache,
                cur_ix,
                max_length,
                base_offset.wrapping_sub(self.chunk_offsets[d]),
                max_distance,
                opts,
                sr,
            ) {
                found = true;
            }
        }
        found
    }

    #[inline(always)]
    pub(crate) fn lookup_all_matches(
        &self,
        data: &[u8],
        ring_buffer_mask: usize,
        cur_ix: usize,
        mut min_length: usize,
        max_length: usize,
        max_ring_buffer_distance: usize,
        max_distance: usize,
        matches: &mut [u64],
        match_limit: usize,
    ) -> usize {
        let base_offset = max_ring_buffer_distance.wrapping_add(self.total_size);
        let mut total_found = 0usize;
        for d in 0..self.num_chunks {
            total_found += self.chunks[d].find_all_matches(
                data,
                ring_buffer_mask,
                cur_ix,
                min_length,
                max_length,
                base_offset.wrapping_sub(self.chunk_offsets[d]),
                max_distance,
                &mut matches[total_found..],
                match_limit - total_found,
            );
            if total_found == match_limit {
                break;
            }
            if total_found > 0 {
                min_length =
                    (BackwardMatch(matches[total_found - 1]).length_and_code() >> 5) as usize;
            }
        }
        total_found
    }
}

enum AttachedChunk<Alloc: BrotliAlloc> {
    None,
    Owned(PreparedDictionary<Alloc>),
    Borrowed(PreparedDictionaryView<'static>),
    #[cfg(feature = "std")]
    Shared(Arc<StandardPreparedDictionary>),
}

impl<Alloc: BrotliAlloc> Default for AttachedChunk<Alloc> {
    fn default() -> Self {
        AttachedChunk::None
    }
}

pub(crate) struct CompoundDictionary<Alloc: BrotliAlloc> {
    num_chunks: usize,
    total_size: usize,
    chunks: [AttachedChunk<Alloc>; SHARED_BROTLI_MAX_COMPOUND_DICTS],
    chunk_offsets: [usize; SHARED_BROTLI_MAX_COMPOUND_DICTS + 1],
}

impl<Alloc: BrotliAlloc> CompoundDictionary<Alloc> {
    pub(crate) fn new() -> Self {
        CompoundDictionary {
            num_chunks: 0,
            total_size: 0,
            chunks: Default::default(),
            chunk_offsets: [0; SHARED_BROTLI_MAX_COMPOUND_DICTS + 1],
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.num_chunks == 0
    }

    pub(crate) fn total_size(&self) -> usize {
        self.total_size
    }

    fn can_attach(&self, length: usize) -> bool {
        if self.num_chunks >= SHARED_BROTLI_MAX_COMPOUND_DICTS {
            return false;
        }
        match self.total_size.checked_add(length) {
            Some(total) => total <= MAX_PREPARED_DICTIONARY_SIZE,
            None => false,
        }
    }

    pub(crate) fn attach_owned(
        &mut self,
        dict: PreparedDictionary<Alloc>,
    ) -> Result<(), PreparedDictionary<Alloc>> {
        let length = dict.source_size();
        if !self.can_attach(length) {
            return Err(dict);
        }
        let idx = self.num_chunks;
        self.total_size += length;
        self.chunk_offsets[idx + 1] = self.total_size;
        self.chunks[idx] = AttachedChunk::Owned(dict);
        self.num_chunks += 1;
        Ok(())
    }

    pub(crate) fn attach_borrowed(&mut self, view: PreparedDictionaryView<'static>) -> bool {
        let length = view.source.len();
        if !self.can_attach(length) {
            return false;
        }
        let idx = self.num_chunks;
        self.total_size += length;
        self.chunk_offsets[idx + 1] = self.total_size;
        self.chunks[idx] = AttachedChunk::Borrowed(view);
        self.num_chunks += 1;
        true
    }

    #[cfg(feature = "std")]
    pub(crate) fn attach_shared(&mut self, dict: Arc<StandardPreparedDictionary>) -> bool {
        let length = dict.source_size();
        if !self.can_attach(length) {
            return false;
        }
        let idx = self.num_chunks;
        self.total_size += length;
        self.chunk_offsets[idx + 1] = self.total_size;
        self.chunks[idx] = AttachedChunk::Shared(dict);
        self.num_chunks += 1;
        true
    }

    pub(crate) fn as_view(&self) -> CompoundDictionaryView<'_> {
        let mut view = CompoundDictionaryView::empty();
        view.num_chunks = self.num_chunks;
        view.total_size = self.total_size;
        view.chunk_offsets = self.chunk_offsets;
        for d in 0..self.num_chunks {
            view.chunks[d] = match self.chunks[d] {
                AttachedChunk::None => PreparedDictionaryView::empty(),
                AttachedChunk::Owned(ref dict) => dict.as_view(),
                AttachedChunk::Borrowed(v) => v,
                #[cfg(feature = "std")]
                AttachedChunk::Shared(ref dict) => dict.as_view(),
            };
        }
        view
    }

    pub(crate) fn destroy(&mut self, alloc: &mut Alloc) {
        for chunk in self.chunks.iter_mut() {
            if let AttachedChunk::Owned(mut dict) = core::mem::take(chunk) {
                dict.free(alloc);
            }
        }
        self.num_chunks = 0;
        self.total_size = 0;
        self.chunk_offsets = [0; SHARED_BROTLI_MAX_COMPOUND_DICTS + 1];
    }
}
