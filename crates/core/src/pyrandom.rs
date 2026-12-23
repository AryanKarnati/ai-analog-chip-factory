//! Python's `random.Random`, number for number.
//!
//! The split of sealed test items is a draw that anyone can repeat with `tools/builtin/seal_tests.py`, and the dry run
//! draws its luck from the order, the task and the try. Both must come out the same as they did in Python.

use sha2::{Digest, Sha512};

const N: usize = 624;
const M: usize = 397;

/// The Mersenne Twister with Python's seeding and Python's ways to draw.
pub struct Random {
    state: [u32; N],
    at: usize,
}

impl Random {
    /// `random.Random(seed)` for a whole number (Python uses its absolute value).
    pub fn from_int(seed: u64) -> Random {
        let (low, high) = (seed as u32, (seed >> 32) as u32);
        Random::from_words(if high == 0 { vec![low] } else { vec![low, high] })
    }

    /// `random.Random(text)`.
    pub fn from_text(text: &str) -> Random {
        let mut bytes = text.as_bytes().to_vec();
        bytes.extend(Sha512::digest(text.as_bytes()));
        // the bytes are one big-endian whole number; the words are its 32-bit digits, lowest first
        let mut words: Vec<u32> = bytes.rchunks(4).map(|c| c.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b))).collect();
        while words.len() > 1 && words.last() == Some(&0) {
            words.pop();
        }
        Random::from_words(words)
    }

    fn from_words(key: Vec<u32>) -> Random {
        let mut mt = [0u32; N];
        mt[0] = 19_650_218;
        for i in 1..N {
            mt[i] = 1_812_433_253u32.wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_add(i as u32);
        }
        let (mut i, mut j) = (1, 0);
        for _ in 0..N.max(key.len()) {
            mt[i] = (mt[i] ^ (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1_664_525)).wrapping_add(key[j]).wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= N {
                mt[0] = mt[N - 1];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..N - 1 {
            mt[i] = (mt[i] ^ (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1_566_083_941)).wrapping_sub(i as u32);
            i += 1;
            if i >= N {
                mt[0] = mt[N - 1];
                i = 1;
            }
        }
        mt[0] = 0x8000_0000;
        Random { state: mt, at: N }
    }

    fn next_word(&mut self) -> u32 {
        if self.at >= N {
            for k in 0..N {
                let y = (self.state[k] & 0x8000_0000) | (self.state[(k + 1) % N] & 0x7fff_ffff);
                self.state[k] = self.state[(k + M) % N] ^ (y >> 1) ^ if y & 1 == 1 { 0x9908_b0df } else { 0 };
            }
            self.at = 0;
        }
        let mut y = self.state[self.at];
        self.at += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// `random()`: a float from 0 up to 1.
    pub fn random(&mut self) -> f64 {
        let a = f64::from(self.next_word() >> 5);
        let b = f64::from(self.next_word() >> 6);
        (a * 67_108_864.0 + b) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// `uniform(low, high)`.
    pub fn uniform(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.random()
    }

    /// A whole number from 0 up to n (n itself never). n must be 1 or more, and fit in 32 bits.
    pub fn below(&mut self, n: usize) -> usize {
        assert!(n >= 1 && n <= u32::MAX as usize);
        let bits = usize::BITS - n.leading_zeros();
        loop {
            let r = (self.next_word() >> (32 - bits)) as usize;
            if r < n {
                return r;
            }
        }
    }

    /// `shuffle(items)`.
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(i + 1);
            items.swap(i, j);
        }
    }

    /// `choice(items)`. The list must not be empty.
    pub fn choice<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    /// `choices(items, weights=weights)[0]`.
    pub fn weighted<'a, T>(&mut self, items: &'a [T], weights: &[f64]) -> &'a T {
        let mut sums = Vec::with_capacity(weights.len());
        let mut total = 0.0;
        for w in weights {
            total += w;
            sums.push(total);
        }
        let x = self.random() * total;
        let i = sums[..sums.len() - 1].iter().take_while(|s| **s <= x).count();
        &items[i]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every expected value below was printed by Python 3.12's random module.

    #[test]
    fn draws_match_python() {
        let mut r = Random::from_int(42);
        assert_eq!([r.random(), r.random()], [0.6394267984578837, 0.025010755222666936]);
        let mut r = Random::from_int(5_000_000_000);
        assert_eq!(r.random(), 0.08666010167354754);
        let mut r = Random::from_text("2026|order-1|foundry");
        assert_eq!([r.random(), r.uniform(0.5, 2.0)], [0.668946939045265, 1.6562575550361494]);
        let mut items: Vec<usize> = (0..10).collect();
        Random::from_int(7).shuffle(&mut items);
        assert_eq!(items, [8, 3, 1, 4, 7, 0, 9, 6, 2, 5]);
        let mut r = Random::from_text("x");
        assert_eq!([*r.choice(&[1, 2, 3, 4, 5]), *r.choice(&[1, 2, 3, 4, 5]), *r.choice(&[1, 2, 3, 4, 5])], [3, 5, 5]);
        let mut r = Random::from_int(3);
        let drawn: Vec<char> = (0..8).map(|_| *r.weighted(&['a', 'b', 'c', 'd'], &[0.55, 0.25, 0.15, 0.05])).collect();
        assert_eq!(drawn.iter().collect::<String>(), "aaabbaac");
    }
}
