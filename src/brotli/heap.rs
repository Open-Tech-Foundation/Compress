//! The allocator Dropbox's Brotli crates are given.
//!
//! They take their memory through a pluggable allocator so that they need no
//! `std`. Their own heap allocator (`alloc-stdlib`) needs `std`, so this is a
//! safe one over `alloc`: every cell is a zero-initialised boxed slice.

use alloc::boxed::Box;
use alloc::vec;

use brotli_decompressor::{Allocator, SliceWrapper, SliceWrapperMut};

/// A block of memory handed to the Brotli crates.
#[derive(Debug, Default)]
pub(crate) struct Cell<T>(Box<[T]>);

impl<T> SliceWrapper<T> for Cell<T> {
    fn slice(&self) -> &[T] {
        &self.0
    }
}

impl<T> SliceWrapperMut<T> for Cell<T> {
    fn slice_mut(&mut self) -> &mut [T] {
        &mut self.0
    }
}

/// Allocates [`Cell`]s of any element type from the global allocator.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Heap;

impl<T: Clone + Default> Allocator<T> for Heap {
    type AllocatedMemory = Cell<T>;

    fn alloc_cell(&mut self, len: usize) -> Cell<T> {
        Cell(vec![T::default(); len].into_boxed_slice())
    }

    fn free_cell(&mut self, _cell: Cell<T>) {}
}
