//! Buffer layout in JSFX memory.
//!
//! EEL2 splits memory into blocks of 65,536 slots. An FFT or an MDCT does
//! nothing when its data crosses a block, so each buffer of 65,536 slots or
//! fewer goes inside one block. Buffers go first-fit, in declaration order: a
//! buffer takes the lowest gap that holds it.

/// The number of slots in one EEL2 memory block.
pub const BLOCK: u64 = 65536;

#[derive(Default)]
pub struct Memory {
    /// Gaps between placed buffers, as `start..end`, in address order.
    gaps: Vec<(u64, u64)>,
    /// One past the highest slot in use.
    end: u64,
}

impl Memory {
    /// One past the highest memory slot currently in use.
    pub fn used(&self) -> u64 {
        self.end
    }
    /// Places a buffer of `length` slots and returns its first slot. Returns
    /// `Err` with the slots the layout would need when it ends past `limit`.
    pub fn place(&mut self, length: u64, limit: u64) -> Result<u64, u64> {
        for i in 0..self.gaps.len() {
            let (start, end) = self.gaps[i];
            let at = fit(start, length);
            if at + length <= end {
                let mut rest = Vec::new();
                if at > start {
                    rest.push((start, at));
                }
                if at + length < end {
                    rest.push((at + length, end));
                }
                self.gaps.splice(i..=i, rest);
                return Ok(at);
            }
        }
        let at = fit(self.end, length);
        if at + length > limit {
            return Err(at + length);
        }
        if at > self.end {
            self.gaps.push((self.end, at));
        }
        self.end = at + length;
        Ok(at)
    }
}

/// The first slot from `start` where a buffer of `length` slots keeps to one
/// block. A buffer longer than a block cannot, so it starts at `start`.
fn fit(start: u64, length: u64) -> u64 {
    if length <= BLOCK && start / BLOCK != (start + length - 1) / BLOCK {
        start.next_multiple_of(BLOCK)
    } else {
        start
    }
}
