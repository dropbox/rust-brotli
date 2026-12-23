pub use crate::memory::Allocator;
use crate::memory::{try_alloc_cell, AllocError};

#[cfg(feature = "std")]
use alloc_stdlib::StandardAlloc;

use super::cluster::HistogramPair;
use super::command::Command;
use super::entropy_encode::HuffmanTree;
use super::hash_to_binary_tree::ZopfliNode;
use super::histogram::{ContextType, HistogramCommand, HistogramDistance, HistogramLiteral};
use super::interface::StaticCommand;
use super::util::floatX;
use super::{s16, v8, PDF};
/*
struct CombiningAllocator<T1, T2, AllocT1:Allocator<T1>, AllocT2:Allocator<T2>>(AllocT1, AllocT2);

impl <T1, T2, AllocT1:Allocator<T1>, AllocT2:Allocator<T2>> CombiningAllocator<T1, T2, AllocT1, AllocT2> {
  pub fn new(a: AllocT1, b: AllocT2) -> Self {
    CombiningAllocator(a, b)
  }
}

impl <T1, T2, AllocT1:Allocator<T1>, AllocT2:Allocator<T2>> Allocator<T1> for CombiningAllocator<T1, T2, AllocT1, AllocT2> {

}


impl <T1, T2, AllocT1:Allocator<T1>, AllocT2:Allocator<T2>> Allocator<T2> for CombiningAllocator<T1, T2, AllocT1, AllocT2> {

}
*/

pub trait BrotliAlloc:
    Allocator<u8>
    + Allocator<u16>
    + Allocator<i32>
    + Allocator<u32>
    + Allocator<u64>
    + Allocator<Command>
    + Allocator<super::util::floatX>
    + Allocator<v8>
    + Allocator<s16>
    + Allocator<PDF>
    + Allocator<StaticCommand>
    + Allocator<HistogramLiteral>
    + Allocator<HistogramCommand>
    + Allocator<HistogramDistance>
    + Allocator<HistogramPair>
    + Allocator<ContextType>
    + Allocator<HuffmanTree>
    + Allocator<ZopfliNode>
{
    /// At least `len` cells for an `AdvHasher` bucket table. The cells may hold the
    /// contents of an earlier table and not zeros: the hasher reads only the cells of a
    /// bucket that `num` counts, and `num` is always allocated fresh.
    fn alloc_u32_table(
        &mut self,
        len: usize,
    ) -> Result<<Self as Allocator<u32>>::AllocatedMemory, AllocError>
    where
        Self: Sized,
    {
        try_alloc_cell::<u32, _>(self, len)
    }
    /// Frees what `alloc_u32_table` gave.
    fn free_u32_table(&mut self, table: <Self as Allocator<u32>>::AllocatedMemory) {
        <Self as Allocator<u32>>::free_cell(self, table)
    }
    /// At least `len` commands for the command buffer, which the encoder writes before it
    /// reads: they may be more than `len` and may hold old commands.
    fn alloc_commands(
        &mut self,
        len: usize,
    ) -> Result<<Self as Allocator<Command>>::AllocatedMemory, AllocError>
    where
        Self: Sized,
    {
        try_alloc_cell::<Command, _>(self, len)
    }
    /// Frees what `alloc_commands` gave.
    fn free_commands(&mut self, commands: <Self as Allocator<Command>>::AllocatedMemory) {
        <Self as Allocator<Command>>::free_cell(self, commands)
    }
    /// At least `len` bytes for the input ring buffer, which the encoder writes before it
    /// reads (the C encoder does not zero its ring buffer either): they may hold old input.
    fn alloc_ring(
        &mut self,
        len: usize,
    ) -> Result<<Self as Allocator<u8>>::AllocatedMemory, AllocError>
    where
        Self: Sized,
    {
        try_alloc_cell::<u8, _>(self, len)
    }
    /// Frees what `alloc_ring` gave.
    fn free_ring(&mut self, ring: <Self as Allocator<u8>>::AllocatedMemory) {
        <Self as Allocator<u8>>::free_cell(self, ring)
    }
}

/// `StandardAlloc` keeps the large buffers that the encoder writes before it reads
/// (`recycle`), so that the next encoder on the same thread does not have to get them
/// zeroed from the system again.
#[cfg(feature = "std")]
impl BrotliAlloc for StandardAlloc {
    fn alloc_u32_table(
        &mut self,
        len: usize,
    ) -> Result<<Self as Allocator<u32>>::AllocatedMemory, AllocError> {
        match recycle::take(&recycle::TABLES, len, len) {
            Some(table) => Ok(std::vec::Vec::from(table).into()),
            None => try_alloc_cell::<u32, _>(self, len),
        }
    }
    fn free_u32_table(&mut self, table: <Self as Allocator<u32>>::AllocatedMemory) {
        recycle::give(&recycle::TABLES, table.into(), recycle::MAX_KEPT_BYTES);
    }
    fn alloc_commands(
        &mut self,
        len: usize,
    ) -> Result<<Self as Allocator<Command>>::AllocatedMemory, AllocError> {
        match recycle::take(&recycle::COMMANDS, len, len.saturating_mul(4)) {
            Some(commands) => Ok(std::vec::Vec::from(commands).into()),
            None => try_alloc_cell::<Command, _>(self, len),
        }
    }
    fn free_commands(&mut self, commands: <Self as Allocator<Command>>::AllocatedMemory) {
        recycle::give(&recycle::COMMANDS, commands.into(), recycle::MAX_KEPT_BYTES);
    }
    fn alloc_ring(
        &mut self,
        len: usize,
    ) -> Result<<Self as Allocator<u8>>::AllocatedMemory, AllocError> {
        match recycle::take(&recycle::RINGS, len, len) {
            #[allow(unused_mut)]
            Some(mut ring) => {
                // Debug builds fill a kept ring with a pattern, so that a read of a byte the
                // encoder has not written shows up as different output.
                #[cfg(debug_assertions)]
                for byte in ring.iter_mut() {
                    *byte = 0xa5;
                }
                Ok(std::vec::Vec::from(ring).into())
            }
            None => try_alloc_cell::<u8, _>(self, len),
        }
    }
    fn free_ring(&mut self, ring: <Self as Allocator<u8>>::AllocatedMemory) {
        recycle::give(&recycle::RINGS, ring.into(), recycle::MAX_KEPT_RING_BYTES);
    }
}

/// Per-thread pools of the encoder's large buffers. A fresh buffer from `StandardAlloc`
/// is zeroed on every allocation; for a quality 5 encoder that is a 1 MiB bucket table, a
/// command buffer of about 12 bytes per input byte and a ring buffer of twice the window,
/// each of which the encoder overwrites before it reads it. A kept buffer was initialised
/// when it was first allocated, so reusing it needs no unsafe code.
#[cfg(feature = "std")]
mod recycle {
    use core::cell::RefCell;
    use std::boxed::Box;
    use std::thread::LocalKey;
    use std::vec::Vec;

    use super::Command;

    /// Buffers kept per kind and thread.
    const MAX_KEPT: usize = 2;
    /// The largest table or command buffer kept, in bytes.
    pub const MAX_KEPT_BYTES: usize = 8 << 20;
    /// The largest ring buffer kept: twice a 4 MiB window (lgwin 22) and a block.
    pub const MAX_KEPT_RING_BYTES: usize = (8 << 20) + (1 << 17);
    /// Below this, a fresh allocation is as cheap.
    const MIN_KEPT_BYTES: usize = 16 << 10;

    type Pool<T> = RefCell<Vec<Box<[T]>>>;

    thread_local! {
        pub static TABLES: Pool<u32> = const { RefCell::new(Vec::new()) };
        pub static COMMANDS: Pool<Command> = const { RefCell::new(Vec::new()) };
        pub static RINGS: Pool<u8> = const { RefCell::new(Vec::new()) };
    }

    /// The smallest kept buffer of `min_len..=max_len` cells, if there is one.
    pub fn take<T: 'static>(
        pool: &'static LocalKey<Pool<T>>,
        min_len: usize,
        max_len: usize,
    ) -> Option<Box<[T]>> {
        if min_len.saturating_mul(core::mem::size_of::<T>()) < MIN_KEPT_BYTES {
            return None;
        }
        pool.try_with(|kept| {
            let mut kept = kept.try_borrow_mut().ok()?;
            let mut best: Option<usize> = None;
            for (at, buffer) in kept.iter().enumerate() {
                let fits = buffer.len() >= min_len && buffer.len() <= max_len;
                if fits && best.map_or(true, |b| buffer.len() < kept[b].len()) {
                    best = Some(at);
                }
            }
            best.map(|at| kept.swap_remove(at))
        })
        .ok()?
    }

    /// Keeps `buffer` for a later `take` when it is in the size range. A full pool keeps the
    /// larger buffers: a smaller kept one makes way, so that the small ring of an encoder's
    /// short first write cannot hold a slot that the full-size rings need.
    pub fn give<T: 'static>(pool: &'static LocalKey<Pool<T>>, buffer: Box<[T]>, max_bytes: usize) {
        let bytes = buffer.len().saturating_mul(core::mem::size_of::<T>());
        if bytes < MIN_KEPT_BYTES || bytes > max_bytes {
            return;
        }
        let _ = pool.try_with(|kept| {
            if let Ok(mut kept) = kept.try_borrow_mut() {
                if kept.len() < MAX_KEPT {
                    kept.push(buffer);
                } else if let Some(at) = (0..kept.len()).min_by_key(|&at| kept[at].len()) {
                    if kept[at].len() < buffer.len() {
                        kept[at] = buffer;
                    }
                }
            }
        });
    }

    /// Drops every buffer kept on this thread.
    pub fn clear() {
        fn empty<T: 'static>(pool: &'static LocalKey<Pool<T>>) {
            let _ = pool.try_with(|kept| {
                if let Ok(mut kept) = kept.try_borrow_mut() {
                    *kept = Vec::new();
                }
            });
        }
        empty(&TABLES);
        empty(&COMMANDS);
        empty(&RINGS);
    }

    /// The lengths of the buffers `pool` keeps on this thread.
    #[cfg(test)]
    pub fn kept_lens<T: 'static>(pool: &'static LocalKey<Pool<T>>) -> Vec<usize> {
        pool.with(|kept| kept.borrow().iter().map(|b| b.len()).collect())
    }
}

/// Gives back the encoder buffers that `StandardAlloc` keeps for reuse on this thread
/// (at most two bucket tables, two command buffers and two ring buffers, up to about
/// 8 MiB each). Call it when the thread goes idle: they are kept for the thread's life
/// otherwise. The next encoder on the thread allocates them fresh again.
#[cfg(feature = "std")]
pub fn free_thread_buffers() {
    recycle::clear();
}

#[cfg(all(test, feature = "std"))]
mod recycle_test {
    use super::recycle;
    use std::io::Write;
    use std::vec::Vec;

    /// The rings an encoder leaves to the pool: a first write of `first` bytes (a ring of
    /// that size when it is less than a block), then a block, so the ring grows to full size.
    fn encode(first: usize) {
        let input: Vec<u8> = (0..first + (1 << 16))
            .map(|i| (i * 7 % 251) as u8)
            .collect();
        let mut writer = crate::CompressorWriter::new(Vec::new(), 4096, 5, 22);
        writer.write_all(&input[..first]).unwrap();
        writer.flush().unwrap();
        writer.write_all(&input[first..]).unwrap();
        drop(writer.into_inner());
    }

    #[test]
    fn small_first_writes_leave_room_for_full_rings() {
        recycle::clear();
        encode(1 << 16);
        let full = recycle::kept_lens(&recycle::RINGS);
        assert_eq!(full.len(), 1);
        let full = full[0];
        recycle::clear();
        // Small first writes of different lengths, each ring given back when the ring
        // grows: they used to fill both slots, and every full ring after that was dropped.
        for first in [20_000, 30_000, 40_000, 50_000] {
            encode(first);
        }
        assert!(recycle::kept_lens(&recycle::RINGS).contains(&full));
        recycle::clear();
    }

    #[test]
    fn free_thread_buffers_empties_the_pools() {
        encode(1 << 16);
        assert!(!recycle::kept_lens(&recycle::RINGS).is_empty());
        assert!(!recycle::kept_lens(&recycle::TABLES).is_empty());
        super::free_thread_buffers();
        assert!(recycle::kept_lens(&recycle::RINGS).is_empty());
        assert!(recycle::kept_lens(&recycle::TABLES).is_empty());
        assert!(recycle::kept_lens(&recycle::COMMANDS).is_empty());
    }
}

pub struct CombiningAllocator<
    AllocU8: Allocator<u8>,
    AllocU16: Allocator<u16>,
    AllocI32: Allocator<i32>,
    AllocU32: Allocator<u32>,
    AllocU64: Allocator<u64>,
    AllocCommand: Allocator<Command>,
    AllocFloatX: Allocator<floatX>,
    AllocV8: Allocator<v8>,
    AllocS16: Allocator<s16>,
    AllocPDF: Allocator<PDF>,
    AllocStaticCommand: Allocator<StaticCommand>,
    AllocHistogramLiteral: Allocator<HistogramLiteral>,
    AllocHistogramCommand: Allocator<HistogramCommand>,
    AllocHistogramDistance: Allocator<HistogramDistance>,
    AllocHistogramPair: Allocator<HistogramPair>,
    AllocContextType: Allocator<ContextType>,
    AllocHuffmanTree: Allocator<HuffmanTree>,
    AllocZopfliNode: Allocator<ZopfliNode>,
> {
    alloc_u8: AllocU8,
    alloc_u16: AllocU16,
    alloc_i32: AllocI32,
    alloc_u32: AllocU32,
    alloc_u64: AllocU64,
    alloc_c: AllocCommand,
    alloc_f: AllocFloatX,
    alloc_f32x8: AllocV8,
    alloc_i16x16: AllocS16,
    alloc_pdf: AllocPDF,
    alloc_sc: AllocStaticCommand,
    alloc_hl: AllocHistogramLiteral,
    alloc_hc: AllocHistogramCommand,
    alloc_hd: AllocHistogramDistance,
    alloc_hp: AllocHistogramPair,
    alloc_ct: AllocContextType,
    alloc_ht: AllocHuffmanTree,
    alloc_zn: AllocZopfliNode,
}

impl<
        AllocU8: Allocator<u8>,
        AllocU16: Allocator<u16>,
        AllocI32: Allocator<i32>,
        AllocU32: Allocator<u32>,
        AllocU64: Allocator<u64>,
        AllocCommand: Allocator<Command>,
        AllocFloatX: Allocator<floatX>,
        AllocV8: Allocator<v8>,
        AllocS16: Allocator<s16>,
        AllocPDF: Allocator<PDF>,
        AllocStaticCommand: Allocator<StaticCommand>,
        AllocHistogramLiteral: Allocator<HistogramLiteral>,
        AllocHistogramCommand: Allocator<HistogramCommand>,
        AllocHistogramDistance: Allocator<HistogramDistance>,
        AllocHistogramPair: Allocator<HistogramPair>,
        AllocContextType: Allocator<ContextType>,
        AllocHuffmanTree: Allocator<HuffmanTree>,
        AllocZopfliNode: Allocator<ZopfliNode>,
    >
    CombiningAllocator<
        AllocU8,
        AllocU16,
        AllocI32,
        AllocU32,
        AllocU64,
        AllocCommand,
        AllocFloatX,
        AllocV8,
        AllocS16,
        AllocPDF,
        AllocStaticCommand,
        AllocHistogramLiteral,
        AllocHistogramCommand,
        AllocHistogramDistance,
        AllocHistogramPair,
        AllocContextType,
        AllocHuffmanTree,
        AllocZopfliNode,
    >
{
    pub fn new(
        alloc_u8: AllocU8,
        alloc_u16: AllocU16,
        alloc_i32: AllocI32,
        alloc_u32: AllocU32,
        alloc_u64: AllocU64,
        alloc_c: AllocCommand,
        alloc_f: AllocFloatX,
        alloc_f32x8: AllocV8,
        alloc_i16x16: AllocS16,
        alloc_pdf: AllocPDF,
        alloc_sc: AllocStaticCommand,
        alloc_hl: AllocHistogramLiteral,
        alloc_hc: AllocHistogramCommand,
        alloc_hd: AllocHistogramDistance,
        alloc_hp: AllocHistogramPair,
        alloc_ct: AllocContextType,
        alloc_ht: AllocHuffmanTree,
        alloc_zn: AllocZopfliNode,
    ) -> Self {
        CombiningAllocator {
            alloc_u8,
            alloc_u16,
            alloc_i32,
            alloc_u32,
            alloc_u64,
            alloc_c,
            alloc_f,
            alloc_f32x8,
            alloc_i16x16,
            alloc_pdf,
            alloc_sc,
            alloc_hl,
            alloc_hc,
            alloc_hd,
            alloc_hp,
            alloc_ct,
            alloc_ht,
            alloc_zn,
        }
    }
}

impl<
        AllocU8: Allocator<u8>,
        AllocU16: Allocator<u16>,
        AllocI32: Allocator<i32>,
        AllocU32: Allocator<u32>,
        AllocU64: Allocator<u64>,
        AllocCommand: Allocator<Command>,
        AllocFloatX: Allocator<floatX>,
        AllocV8: Allocator<v8>,
        AllocS16: Allocator<s16>,
        AllocPDF: Allocator<PDF>,
        AllocStaticCommand: Allocator<StaticCommand>,
        AllocHistogramLiteral: Allocator<HistogramLiteral>,
        AllocHistogramCommand: Allocator<HistogramCommand>,
        AllocHistogramDistance: Allocator<HistogramDistance>,
        AllocHistogramPair: Allocator<HistogramPair>,
        AllocContextType: Allocator<ContextType>,
        AllocHuffmanTree: Allocator<HuffmanTree>,
        AllocZopfliNode: Allocator<ZopfliNode>,
    > BrotliAlloc
    for CombiningAllocator<
        AllocU8,
        AllocU16,
        AllocI32,
        AllocU32,
        AllocU64,
        AllocCommand,
        AllocFloatX,
        AllocV8,
        AllocS16,
        AllocPDF,
        AllocStaticCommand,
        AllocHistogramLiteral,
        AllocHistogramCommand,
        AllocHistogramDistance,
        AllocHistogramPair,
        AllocContextType,
        AllocHuffmanTree,
        AllocZopfliNode,
    >
{
}

impl<
        AllocU8: Allocator<u8> + Default,
        AllocU16: Allocator<u16> + Default,
        AllocI32: Allocator<i32> + Default,
        AllocU32: Allocator<u32> + Default,
        AllocU64: Allocator<u64> + Default,
        AllocCommand: Allocator<Command> + Default,
        AllocFloatX: Allocator<floatX> + Default,
        AllocV8: Allocator<v8> + Default,
        AllocS16: Allocator<s16> + Default,
        AllocPDF: Allocator<PDF> + Default,
        AllocStaticCommand: Allocator<StaticCommand> + Default,
        AllocHistogramLiteral: Allocator<HistogramLiteral> + Default,
        AllocHistogramCommand: Allocator<HistogramCommand> + Default,
        AllocHistogramDistance: Allocator<HistogramDistance> + Default,
        AllocHistogramPair: Allocator<HistogramPair> + Default,
        AllocContextType: Allocator<ContextType> + Default,
        AllocHuffmanTree: Allocator<HuffmanTree> + Default,
        AllocZopfliNode: Allocator<ZopfliNode> + Default,
    > Default
    for CombiningAllocator<
        AllocU8,
        AllocU16,
        AllocI32,
        AllocU32,
        AllocU64,
        AllocCommand,
        AllocFloatX,
        AllocV8,
        AllocS16,
        AllocPDF,
        AllocStaticCommand,
        AllocHistogramLiteral,
        AllocHistogramCommand,
        AllocHistogramDistance,
        AllocHistogramPair,
        AllocContextType,
        AllocHuffmanTree,
        AllocZopfliNode,
    >
{
    fn default() -> Self {
        CombiningAllocator {
            alloc_u8: AllocU8::default(),
            alloc_u16: AllocU16::default(),
            alloc_i32: AllocI32::default(),
            alloc_u32: AllocU32::default(),
            alloc_u64: AllocU64::default(),
            alloc_c: AllocCommand::default(),
            alloc_f: AllocFloatX::default(),
            alloc_f32x8: AllocV8::default(),
            alloc_i16x16: AllocS16::default(),
            alloc_pdf: AllocPDF::default(),
            alloc_sc: AllocStaticCommand::default(),
            alloc_hl: AllocHistogramLiteral::default(),
            alloc_hc: AllocHistogramCommand::default(),
            alloc_hd: AllocHistogramDistance::default(),
            alloc_hp: AllocHistogramPair::default(),
            alloc_ct: AllocContextType::default(),
            alloc_ht: AllocHuffmanTree::default(),
            alloc_zn: AllocZopfliNode::default(),
        }
    }
}

impl<
        AllocU8: Allocator<u8> + Clone,
        AllocU16: Allocator<u16> + Clone,
        AllocI32: Allocator<i32> + Clone,
        AllocU32: Allocator<u32> + Clone,
        AllocU64: Allocator<u64> + Clone,
        AllocCommand: Allocator<Command> + Clone,
        AllocFloatX: Allocator<floatX> + Clone,
        AllocV8: Allocator<v8> + Clone,
        AllocS16: Allocator<s16> + Clone,
        AllocPDF: Allocator<PDF> + Clone,
        AllocStaticCommand: Allocator<StaticCommand> + Clone,
        AllocHistogramLiteral: Allocator<HistogramLiteral> + Clone,
        AllocHistogramCommand: Allocator<HistogramCommand> + Clone,
        AllocHistogramDistance: Allocator<HistogramDistance> + Clone,
        AllocHistogramPair: Allocator<HistogramPair> + Clone,
        AllocContextType: Allocator<ContextType> + Clone,
        AllocHuffmanTree: Allocator<HuffmanTree> + Clone,
        AllocZopfliNode: Allocator<ZopfliNode> + Clone,
    > Clone
    for CombiningAllocator<
        AllocU8,
        AllocU16,
        AllocI32,
        AllocU32,
        AllocU64,
        AllocCommand,
        AllocFloatX,
        AllocV8,
        AllocS16,
        AllocPDF,
        AllocStaticCommand,
        AllocHistogramLiteral,
        AllocHistogramCommand,
        AllocHistogramDistance,
        AllocHistogramPair,
        AllocContextType,
        AllocHuffmanTree,
        AllocZopfliNode,
    >
{
    fn clone(&self) -> Self {
        CombiningAllocator {
            alloc_u8: self.alloc_u8.clone(),
            alloc_u16: self.alloc_u16.clone(),
            alloc_i32: self.alloc_i32.clone(),
            alloc_u32: self.alloc_u32.clone(),
            alloc_u64: self.alloc_u64.clone(),
            alloc_c: self.alloc_c.clone(),
            alloc_f: self.alloc_f.clone(),
            alloc_f32x8: self.alloc_f32x8.clone(),
            alloc_i16x16: self.alloc_i16x16.clone(),
            alloc_pdf: self.alloc_pdf.clone(),
            alloc_sc: self.alloc_sc.clone(),
            alloc_hl: self.alloc_hl.clone(),
            alloc_hc: self.alloc_hc.clone(),
            alloc_hd: self.alloc_hd.clone(),
            alloc_hp: self.alloc_hp.clone(),
            alloc_ct: self.alloc_ct.clone(),
            alloc_ht: self.alloc_ht.clone(),
            alloc_zn: self.alloc_zn.clone(),
        }
    }
}

impl<
        AllocU8: Allocator<u8> + Copy,
        AllocU16: Allocator<u16> + Copy,
        AllocI32: Allocator<i32> + Copy,
        AllocU32: Allocator<u32> + Copy,
        AllocU64: Allocator<u64> + Copy,
        AllocCommand: Allocator<Command> + Copy,
        AllocFloatX: Allocator<floatX> + Copy,
        AllocV8: Allocator<v8> + Copy,
        AllocS16: Allocator<s16> + Copy,
        AllocPDF: Allocator<PDF> + Copy,
        AllocStaticCommand: Allocator<StaticCommand> + Copy,
        AllocHistogramLiteral: Allocator<HistogramLiteral> + Copy,
        AllocHistogramCommand: Allocator<HistogramCommand> + Copy,
        AllocHistogramDistance: Allocator<HistogramDistance> + Copy,
        AllocHistogramPair: Allocator<HistogramPair> + Copy,
        AllocContextType: Allocator<ContextType> + Copy,
        AllocHuffmanTree: Allocator<HuffmanTree> + Copy,
        AllocZopfliNode: Allocator<ZopfliNode> + Copy,
    > Copy
    for CombiningAllocator<
        AllocU8,
        AllocU16,
        AllocI32,
        AllocU32,
        AllocU64,
        AllocCommand,
        AllocFloatX,
        AllocV8,
        AllocS16,
        AllocPDF,
        AllocStaticCommand,
        AllocHistogramLiteral,
        AllocHistogramCommand,
        AllocHistogramDistance,
        AllocHistogramPair,
        AllocContextType,
        AllocHuffmanTree,
        AllocZopfliNode,
    >
{
}

macro_rules! implement_allocator {
    ($bound_name: ty,
   $type_name: ty,
   $sub_type_name: ty,
   $local_name: ident) => {
        impl<
                AllocU8: Allocator<u8>,
                AllocU16: Allocator<u16>,
                AllocI32: Allocator<i32>,
                AllocU32: Allocator<u32>,
                AllocU64: Allocator<u64>,
                AllocCommand: Allocator<Command>,
                AllocFloatX: Allocator<floatX>,
                AllocV8: Allocator<v8>,
                AllocS16: Allocator<s16>,
                AllocPDF: Allocator<PDF>,
                AllocStaticCommand: Allocator<StaticCommand>,
                AllocHistogramLiteral: Allocator<HistogramLiteral>,
                AllocHistogramCommand: Allocator<HistogramCommand>,
                AllocHistogramDistance: Allocator<HistogramDistance>,
                AllocHistogramPair: Allocator<HistogramPair>,
                AllocContextType: Allocator<ContextType>,
                AllocHuffmanTree: Allocator<HuffmanTree>,
                AllocZopfliNode: Allocator<ZopfliNode>,
            > Allocator<$type_name>
            for CombiningAllocator<
                AllocU8,
                AllocU16,
                AllocI32,
                AllocU32,
                AllocU64,
                AllocCommand,
                AllocFloatX,
                AllocV8,
                AllocS16,
                AllocPDF,
                AllocStaticCommand,
                AllocHistogramLiteral,
                AllocHistogramCommand,
                AllocHistogramDistance,
                AllocHistogramPair,
                AllocContextType,
                AllocHuffmanTree,
                AllocZopfliNode,
            >
        {
            type AllocatedMemory = $sub_type_name;
            // Forward the raw allocator trait contract to the selected allocator.
            #[allow(clippy::disallowed_methods)]
            fn alloc_cell(
                &mut self,
                size: usize,
            ) -> <Self as Allocator<$type_name>>::AllocatedMemory {
                self.$local_name.alloc_cell(size)
            }
            fn free_cell(&mut self, data: <Self as Allocator<$type_name>>::AllocatedMemory) {
                self.$local_name.free_cell(data)
            }
        }
    };
}

implement_allocator!(AllocU8, u8, AllocU8::AllocatedMemory, alloc_u8);
implement_allocator!(AllocU16, u16, AllocU16::AllocatedMemory, alloc_u16);

implement_allocator!(AllocI32, i32, AllocI32::AllocatedMemory, alloc_i32);
implement_allocator!(AllocU32, u32, AllocU32::AllocatedMemory, alloc_u32);
implement_allocator!(AllocU64, u64, AllocU64::AllocatedMemory, alloc_u64);
implement_allocator!(
    AllocCommand,
    Command,
    AllocCommand::AllocatedMemory,
    alloc_c
);
implement_allocator!(AllocFloatX, floatX, AllocFloatX::AllocatedMemory, alloc_f);
implement_allocator!(AllocV8, v8, AllocV8::AllocatedMemory, alloc_f32x8);
implement_allocator!(AllocS16, s16, AllocS16::AllocatedMemory, alloc_i16x16);
implement_allocator!(AllocPDF, PDF, AllocPDF::AllocatedMemory, alloc_pdf);
implement_allocator!(
    AllocStaticCommand,
    StaticCommand,
    AllocStaticCommand::AllocatedMemory,
    alloc_sc
);
implement_allocator!(
    AllocHistogramLiteral,
    HistogramLiteral,
    AllocHistogramLiteral::AllocatedMemory,
    alloc_hl
);
implement_allocator!(
    AllocHistogramCommand,
    HistogramCommand,
    AllocHistogramCommand::AllocatedMemory,
    alloc_hc
);
implement_allocator!(
    AllocHistogramDistance,
    HistogramDistance,
    AllocHistogramDistance::AllocatedMemory,
    alloc_hd
);
implement_allocator!(
    AllocHistogramPair,
    HistogramPair,
    AllocHistogramPair::AllocatedMemory,
    alloc_hp
);
implement_allocator!(
    AllocContextType,
    ContextType,
    AllocContextType::AllocatedMemory,
    alloc_ct
);
implement_allocator!(
    AllocHuffmanTree,
    HuffmanTree,
    AllocHuffmanTree::AllocatedMemory,
    alloc_ht
);
implement_allocator!(
    AllocZopfliNode,
    ZopfliNode,
    AllocZopfliNode::AllocatedMemory,
    alloc_zn
);
