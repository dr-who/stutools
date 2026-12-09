//! The blocks a worker has written, for `-v`'s read-back after the run.
//!
//! One bit per grain of the worker's range. A bit is set only when a completed write covered the whole grain,
//! so a grain a write only partly covered is never checked against data it does not hold. The map is
//! allocated before the run's clock starts; marking and scanning it never allocate.

/// The grain is the largest power of two that divides both the block size and the range's start, kept
/// between one 512-byte sector and 4 KiB.
fn grain_shift(block: usize, lo: u64) -> u32 {
    (block as u64 | lo).trailing_zeros().clamp(9, 12)
}

pub struct Written {
    lo: u64,
    hi: u64,
    shift: u32,
    bits: Vec<u64>,
}

impl Written {
    /// The bytes the map of `[lo, hi)` takes, for the memory budget.
    pub fn bytes(lo: u64, hi: u64, block: usize) -> u64 {
        let grains = (hi - lo).div_ceil(1 << grain_shift(block, lo));
        grains.div_ceil(64) * 8
    }

    pub fn new(lo: u64, hi: u64, block: usize) -> Self {
        let shift = grain_shift(block, lo);
        let grains = (hi - lo).div_ceil(1 << shift);
        Self {
            lo,
            hi,
            shift,
            bits: vec![0; grains.div_ceil(64) as usize],
        }
    }

    pub fn grain(&self) -> u64 {
        1 << self.shift
    }

    /// Records a completed write of `len` bytes at `offset`: every grain it covers whole.
    pub fn mark(&mut self, offset: u64, len: usize) {
        let start = offset.max(self.lo);
        let end = (offset + len as u64).min(self.hi);
        if end <= start {
            return;
        }
        let first = (start - self.lo).div_ceil(self.grain());
        let last = (end - self.lo) >> self.shift;
        let mut i = first;
        while i < last {
            let word = (i / 64) as usize;
            let bit = i % 64;
            let n = (64 - bit).min(last - i);
            let mask = if n == 64 {
                u64::MAX
            } else {
                ((1u64 << n) - 1) << bit
            };
            self.bits[word] |= mask;
            i += n;
        }
    }

    fn is_set(&self, grain: u64) -> bool {
        self.bits[(grain / 64) as usize] & (1 << (grain % 64)) != 0
    }

    /// The first run of written grains at or after byte `from`, at most `max` bytes long (whole grains):
    /// its offset and length, or None when nothing written is left.
    pub fn next_run(&self, from: u64, max: usize) -> Option<(u64, usize)> {
        let grains = (self.hi - self.lo).div_ceil(self.grain());
        let mut i = from
            .max(self.lo)
            .saturating_sub(self.lo)
            .div_ceil(self.grain());
        // Skip whole empty words, then find the first set bit.
        while i < grains {
            let word = self.bits[(i / 64) as usize] >> (i % 64);
            if word == 0 {
                i = (i / 64 + 1) * 64;
                continue;
            }
            i += word.trailing_zeros() as u64;
            break;
        }
        if i >= grains {
            return None;
        }
        let most = (max as u64 >> self.shift).max(1);
        let mut n = 1;
        while n < most && i + n < grains && self.is_set(i + n) {
            n += 1;
        }
        Some((self.lo + (i << self.shift), (n << self.shift) as usize))
    }

    /// The bytes the map holds as written.
    pub fn total(&self) -> u64 {
        self.bits.iter().map(|w| w.count_ones() as u64).sum::<u64>() << self.shift
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(w: &Written, max: usize) -> Vec<(u64, usize)> {
        let mut out = Vec::new();
        let mut from = 0;
        while let Some((offset, len)) = w.next_run(from, max) {
            out.push((offset, len));
            from = offset + len as u64;
        }
        out
    }

    #[test]
    fn only_whole_grains_a_write_covered_are_marked() {
        let mut w = Written::new(0, 1 << 20, 4096);
        assert_eq!(w.grain(), 4096);
        w.mark(4096, 8192);
        // A write that covers no grain whole marks nothing.
        w.mark(20000, 1000);
        // One that starts and ends inside grains marks only the grains between.
        w.mark(40000, 10000);
        assert_eq!(runs(&w, 1 << 20), [(4096, 8192), (40960, 8192)]);
        assert_eq!(w.total(), 16384);
    }

    #[test]
    fn runs_are_cut_at_the_read_size_and_cross_words() {
        let mut w = Written::new(1 << 20, 3 << 20, 65536);
        assert_eq!(
            w.grain(),
            4096,
            "64 KiB blocks from 1 MiB: 4 KiB is the cap"
        );
        w.mark(1 << 20, 1 << 20);
        let r = runs(&w, 65536);
        assert_eq!(r.len(), 16);
        assert!(r.iter().all(|&(_, len)| len == 65536));
        assert_eq!(r[0].0, 1 << 20);
        assert_eq!(w.total(), 1 << 20);
    }

    #[test]
    fn a_range_whose_end_is_not_a_whole_grain_never_marks_past_it() {
        let mut w = Written::new(0, 10000, 4096);
        w.mark(0, 10000);
        assert_eq!(runs(&w, 1 << 20), [(0, 8192)]);
        assert_eq!(Written::bytes(0, 10000, 4096), 8);
    }

    #[test]
    fn an_odd_start_or_block_uses_sector_grains() {
        let w = Written::new(512, 1 << 20, 4096);
        assert_eq!(w.grain(), 512);
        let w = Written::new(0, 1 << 20, 1000);
        assert_eq!(w.grain(), 512);
    }

    #[test]
    fn the_map_of_a_terabyte_of_4k_blocks_is_32_mib() {
        assert_eq!(Written::bytes(0, 1 << 40, 4096), 32 << 20);
    }
}
