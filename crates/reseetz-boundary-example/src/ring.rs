//! Fixed-capacity byte ring buffer over uninitialized storage.
//!
//! The pure-Rust kind of unsafe that Miri can check: raw copies into `MaybeUninit` storage, with
//! the initialized region tracked by `head` and `len`. The public API is safe.
#![expect(unsafe_code, reason = "the boundary: raw copies into MaybeUninit storage")]

use std::mem::MaybeUninit;
use std::ptr;

/// A FIFO of up to `N` bytes. Writes past capacity are truncated; reads drain from the front.
pub struct ByteRing<const N: usize> {
    buf: [MaybeUninit<u8>; N],
    /// Index of the oldest byte. Always `< N`.
    head: usize,
    /// Number of initialized bytes, starting at `head` and wrapping. Always `<= N`.
    len: usize,
}

impl<const N: usize> Default for ByteRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> ByteRing<N> {
    pub const fn new() -> Self {
        const { assert!(N > 0, "ByteRing needs a non-zero capacity") };
        Self { buf: [MaybeUninit::uninit(); N], head: 0, len: 0 }
    }

    pub const fn capacity(&self) -> usize {
        N
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends as many bytes of `src` as fit and returns how many were written.
    pub fn write(&mut self, src: &[u8]) -> usize {
        let n = src.len().min(N - self.len);
        let tail = (self.head + self.len) % N;
        let first = n.min(N - tail);
        self.copy_in(tail, &src[..first]);
        self.copy_in(0, &src[first..n]);
        self.len += n;
        n
    }

    /// Moves up to `dst.len()` of the oldest bytes into `dst` and returns how many were read.
    pub fn read(&mut self, dst: &mut [u8]) -> usize {
        let n = dst.len().min(self.len);
        let first = n.min(N - self.head);
        let (front, back) = dst[..n].split_at_mut(first);
        self.copy_out(self.head, front);
        self.copy_out(0, back);
        self.head = (self.head + n) % N;
        self.len -= n;
        n
    }

    /// Copies `src` into the free slots starting at `at`.
    fn copy_in(&mut self, at: usize, src: &[u8]) {
        // Bounds are checked here, so the raw copy below stays in range.
        let slots = &mut self.buf[at..at + src.len()];
        // SAFETY: `src` and `slots` have the same length, `u8` and `MaybeUninit<u8>` share a
        // layout, and `src` (shared) can't overlap `slots` (borrowed mutably from `self`).
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), slots.as_mut_ptr().cast::<u8>(), src.len()) };
    }

    /// Copies `dst.len()` initialized bytes starting at `at` into `dst`.
    fn copy_out(&self, at: usize, dst: &mut [u8]) {
        let slots = &self.buf[at..at + dst.len()];
        // SAFETY: callers only pass ranges inside the initialized region (`head`, `len`), so every
        // slot read is initialized; the lengths match and `slots` (in `self`) can't overlap the
        // caller's `dst`.
        unsafe { ptr::copy_nonoverlapping(slots.as_ptr().cast::<u8>(), dst.as_mut_ptr(), dst.len()) };
    }
}

#[cfg(test)]
mod tests {
    use super::ByteRing;
    use std::collections::VecDeque;

    #[test]
    fn starts_empty() {
        let mut ring = ByteRing::<4>::new();
        assert!(ring.is_empty());
        assert_eq!(ring.capacity(), 4);
        assert_eq!(ring.read(&mut [0; 4]), 0);
    }

    #[test]
    fn truncates_writes_past_capacity() {
        let mut ring = ByteRing::<4>::new();
        assert_eq!(ring.write(b"abcdef"), 4);
        assert_eq!(ring.write(b"g"), 0);
        let mut out = [0; 8];
        assert_eq!(ring.read(&mut out), 4);
        assert_eq!(&out[..4], b"abcd");
        assert!(ring.is_empty());
    }

    #[test]
    fn wraps_around_the_end() {
        let mut ring = ByteRing::<4>::new();
        ring.write(b"abc");
        let mut out = [0; 2];
        assert_eq!(ring.read(&mut out), 2);
        assert_eq!(&out, b"ab");
        // head = 2, len = 1: this write wraps (slots 3, 0, 1).
        assert_eq!(ring.write(b"def"), 3);
        assert_eq!(ring.len(), 4);
        let mut out = [0; 4];
        // The read wraps too (slots 2, 3, then 0, 1).
        assert_eq!(ring.read(&mut out), 4);
        assert_eq!(&out, b"cdef");
    }

    /// Random interleavings of writes and reads, checked against `VecDeque`.
    #[test]
    fn matches_a_vecdeque_model() {
        let steps = if cfg!(miri) { 200 } else { 5_000 };
        let mut ring = ByteRing::<7>::new();
        let mut model = VecDeque::new();
        let mut seed: u32 = 0x9e37_79b9;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize
        };
        for step in 0..steps {
            let size = next() % 10;
            if next() % 2 == 0 {
                let src: Vec<u8> = (0..size).map(|i| u8::try_from((step + i) % 256).expect("< 256")).collect();
                let wrote = ring.write(&src);
                assert_eq!(wrote, size.min(7 - model.len()));
                model.extend(&src[..wrote]);
            } else {
                let mut dst = vec![0; size];
                let got = ring.read(&mut dst);
                let want: Vec<u8> = model.drain(..size.min(model.len())).collect();
                assert_eq!(&dst[..got], want.as_slice());
            }
            assert_eq!(ring.len(), model.len());
        }
    }
}
