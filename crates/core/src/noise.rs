//! Random and broken input for everything that reads what comes from outside:
//! packets of a server, shapes, files, and SQL that is half typed. The tests
//! that use it are next to the readers, in files called `noise_tests.rs`.
//!
//! The same seed always gives the same input. `OTTERBASE_TEST_SEEDS=0..50000`
//! runs more of them. A stack that overflows ends the tests without a word, so
//! `OTTERBASE_TEST_TRACE=1` prints each seed before it is tried.

use std::{
    fmt::Debug,
    ops::Range,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::Mutex,
    time::{Duration, Instant},
};

/// No input is so hard to read that it takes this long, even on a busy
/// computer.
const TOO_LONG: Duration = Duration::from_secs(30);

/// Numbers that are the same again for the same seed (SplitMix64).
pub(crate) struct Dice(pub u64);

impl Dice {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, count: usize) -> usize {
        (self.next() % count.max(1) as u64) as usize
    }

    pub fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn byte(&mut self) -> u8 {
        self.next() as u8
    }

    /// Up to `longest` bytes of anything.
    pub fn bytes(&mut self, longest: usize) -> Vec<u8> {
        let length = self.below(longest + 1);
        (0..length).map(|_| self.byte()).collect()
    }
}

/// The seeds to try: `default` of them, or those in `OTTERBASE_TEST_SEEDS`.
pub(crate) fn seeds(default: u64) -> Range<u64> {
    match std::env::var("OTTERBASE_TEST_SEEDS") {
        Ok(text) => {
            let (from, to) = text.split_once("..").unwrap();
            from.parse().unwrap()..to.parse().unwrap()
        }
        Err(_) => 0..default,
    }
}

/// Makes an input for each seed and tries it. A panic is passed on with the
/// seed and the input in front of it, and a case that doesn't come to an end
/// stops the tests with both.
pub(crate) fn each_seed<I: Debug>(
    default: u64,
    make: impl Fn(&mut Dice) -> I + Sync,
    attempt: impl Fn(&I),
) {
    let running: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            loop {
                std::thread::sleep(Duration::from_millis(200));
                let Some((seed, since)) = *running.lock().unwrap() else {
                    return;
                };
                if since.elapsed() > TOO_LONG {
                    let input = make(&mut Dice(seed));
                    eprintln!("seed {seed} doesn't come to an end:\n{input:?}");
                    std::process::abort();
                }
            }
        });
        let traces = std::env::var_os("OTTERBASE_TEST_TRACE").is_some();
        let all = || {
            for seed in seeds(default) {
                if traces {
                    eprintln!("seed {seed}");
                }
                *running.lock().unwrap() = Some((seed, Instant::now()));
                let input = make(&mut Dice(seed));
                let outcome = catch_unwind(AssertUnwindSafe(|| attempt(&input)));
                if let Err(panic) = outcome {
                    eprintln!("seed {seed} failed with this input:\n{input:?}");
                    return Err(panic);
                }
            }
            Ok(())
        };
        let outcome = all();
        *running.lock().unwrap() = None;
        if let Err(panic) = outcome {
            resume_unwind(panic);
        }
    });
}

/// Bytes that mean something to many readers: ends of ranges, and the marks
/// that lengths start with.
const EDGES: [u8; 12] = [
    0, 1, 2, 0x7f, 0x80, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe, 0xff, b'\n',
];
/// The same for lengths of four bytes.
const LENGTHS: [u32; 8] = [
    0,
    1,
    2,
    0xff,
    0x7fff_ffff,
    0x8000_0000,
    u32::MAX / 4,
    u32::MAX,
];

/// Breaks valid bytes in a few places.
pub(crate) fn damage(dice: &mut Dice, bytes: &mut Vec<u8>) {
    for _ in 0..1 + dice.below(4) {
        let at = dice.below(bytes.len());
        match dice.below(9) {
            _ if bytes.is_empty() => bytes.push(dice.byte()),
            0 => bytes[at] = dice.byte(),
            1 => bytes[at] ^= 1 << dice.below(8),
            2 => bytes[at] = *dice.pick(&EDGES),
            3 => bytes.insert(at, *dice.pick(&EDGES)),
            4 => drop(bytes.remove(at)),
            5 => bytes.truncate(at),
            6 => {
                // A length that isn't true.
                let length = *dice.pick(&LENGTHS);
                let length = match dice.one_in(2) {
                    true => length.to_le_bytes(),
                    false => length.to_be_bytes(),
                };
                for (byte, new) in bytes[at..].iter_mut().zip(length) {
                    *byte = new;
                }
            }
            7 => {
                // A piece of it once more.
                let end = (at + 1 + dice.below(24)).min(bytes.len());
                let piece = bytes[at..end].to_vec();
                let to = dice.below(bytes.len() + 1);
                bytes.splice(to..to, piece);
            }
            _ => {
                let end = (at + dice.below(24)).min(bytes.len());
                bytes.drain(at..end);
            }
        }
    }
}

/// The place of a character of `text`, or its end.
pub(crate) fn boundary(dice: &mut Dice, text: &str) -> usize {
    let mut at = dice.below(text.len() + 1);
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Breaks valid text in a few places: parts go, come twice, or make room for
/// one of `pieces`, and sometimes the rest is cut off.
pub(crate) fn garble(dice: &mut Dice, text: &str, pieces: &[&str]) -> String {
    let mut text = text.to_owned();
    for _ in 0..1 + dice.below(4) {
        let at = boundary(dice, &text);
        let mut end = (at + dice.below(12)).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        match dice.below(8) {
            0 => text.truncate(at),
            1 => text.replace_range(at..end, ""),
            2 => {
                let piece = text[at..end].to_owned();
                let to = boundary(dice, &text);
                text.insert_str(to, &piece);
            }
            3 => text.replace_range(at..end, dice.pick(pieces)),
            _ => text.insert_str(at, dice.pick(pieces)),
        }
    }
    text
}

/// Text out of `pieces` and single characters, in no order.
pub(crate) fn jumble(dice: &mut Dice, pieces: &[&str], longest: usize) -> String {
    let mut text = String::new();
    for _ in 0..dice.below(longest + 1) {
        match dice.below(4) {
            0 => text.push(char::from(dice.byte() & 0x7f)),
            1 => text.push(char::from_u32(dice.below(0x11_0000) as u32).unwrap_or('é')),
            _ => text.push_str(dice.pick(pieces)),
        }
    }
    text
}
