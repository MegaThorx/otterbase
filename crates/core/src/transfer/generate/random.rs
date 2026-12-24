//! Random numbers that are the same everywhere and forever, because a seed
//! promises the same rows.

/// SplitMix64, by Sebastiano Vigna.
#[derive(Debug, Clone)]
pub struct Random(u64);

impl Random {
    /// Each value of a table has its own, so none depends on another.
    pub fn new(seed: u64, key: u64, row: u64, attempt: u64) -> Self {
        let mut random = Self(seed);
        for part in [key, row, attempt] {
            random.0 = random.next() ^ part;
        }
        random
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// From 0 up to but without `end`.
    pub fn below(&mut self, end: u64) -> u64 {
        ((u128::from(self.next()) * u128::from(end)) >> 64) as u64
    }

    /// From 0 up to but without 1.
    pub fn share(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }

    pub fn of<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

/// FNV-1a.
pub fn key(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Where `ix` goes if the numbers below `len` are shuffled. Every number is
/// hit once.
pub fn shuffled(ix: u64, len: u64, seed: u64) -> u64 {
    let mut random = Random::new(seed, len, 0, 0);
    // Four rounds of a Feistel network over the next power of four, passing
    // over what is too large.
    let half = (64 - len.saturating_sub(1).leading_zeros())
        .div_ceil(2)
        .max(1);
    let mask = (1_u64 << half) - 1;
    let keys: [u64; 4] = std::array::from_fn(|_| random.next());
    let mut at = ix;
    loop {
        let (mut left, mut right) = (at >> half, at & mask);
        for key in keys {
            let mixed = Random(right ^ key).next() & mask;
            (left, right) = (right, left ^ mixed);
        }
        at = (left << half) | right;
        if at < len {
            return at;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_changes() {
        let mut random = Random::new(1, key("a"), 2, 0);
        let first = [random.next(), random.below(100), random.below(100)];
        assert_eq!(first, [4_357_506_609_266_888_961, 2, 45]);
        // As published.
        assert_eq!(Random(0).next(), 0xe220_a839_7b1d_cdaf);
    }

    #[test]
    fn a_shuffle_hits_everything_once() {
        for len in [1, 2, 3, 10, 1000, 4097] {
            let mut hit: Vec<_> = (0..len).map(|ix| shuffled(ix, len, 7)).collect();
            assert!(len < 100 || !hit.is_sorted());
            hit.sort_unstable();
            assert!(hit.into_iter().eq(0..len), "{len}");
        }
    }
}
