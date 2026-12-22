//! Looking for found values in the parts erk found nothing in (docs/erk.md, "What hides a part").

use std::collections::{BTreeSet, HashMap, HashSet};

use super::view::{MAX_NESTING, decode_body};

/// The shortest found value that is looked for in the other parts, in bytes.
pub const MIN_REPEAT_LEN: usize = 8;
/// From this length on, any piece of a found value this long is looked for, so a repeat that was clipped
/// is seen too. It is erk's own shortest enrolled secret (`MIN_SECRET_LEN` in erk-scan). A shorter
/// value is looked for whole, and only if it holds a letter and a digit: `required` or `12345678` is too
/// common to tell a secret from other text.
pub const PIECE_LEN: usize = 16;
/// The most distinct found values, as erk reported them.
pub const MAX_VALUES: usize = 10_000;
/// The most pieces of [`PIECE_LEN`] bytes the found values may have together. It bounds the memory.
pub const MAX_PIECES: usize = 4_194_304;
/// A piece with fewer distinct bytes than this (`----------------`) says nothing about a secret.
const MIN_DISTINCT: u32 = 6;

/// More than [`MAX_VALUES`] values or [`MAX_PIECES`] pieces.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TooMany;

/// The values to look for. One pass over a text finds any of them, however many there are.
#[derive(Default)]
pub(super) struct Values {
    pieces: HashSet<[u8; PIECE_LEN]>,
    /// Values with no piece that says enough, by their first bytes: looked for whole.
    whole: HashMap<[u8; MIN_REPEAT_LEN], Vec<Vec<u8>>>,
    /// One bit for the hash of the first [`MIN_REPEAT_LEN`] bytes of everything above, so nearly every
    /// position of a text is passed over without a lookup.
    filter: Vec<u64>,
}

impl Values {
    /// `found` holds the bytes of the spans. Each is also looked for with its escapes decoded.
    pub(super) fn new(found: &BTreeSet<&str>) -> Result<Self, TooMany> {
        if found.len() > MAX_VALUES {
            return Err(TooMany);
        }
        let mut values = Values::default();
        for value in found {
            let mut value = (*value).to_owned();
            for _ in 0..=MAX_NESTING {
                values.add(value.as_bytes())?;
                let decoded = decode_body(&value);
                if decoded == value {
                    break;
                }
                value = decoded;
            }
        }
        let starts = values.pieces.len().saturating_add(values.whole.len());
        values.filter = vec![0; starts.saturating_mul(16).next_power_of_two().clamp(1 << 16, 1 << 26) / 64];
        let heads: Vec<u64> = values.pieces.iter().filter_map(|p| head(p)).chain(values.whole.keys().filter_map(|k| head(k))).collect();
        for head in heads {
            let (word, bit) = values.slot(head);
            if let Some(word) = values.filter.get_mut(word) {
                *word |= bit;
            }
        }
        Ok(values)
    }

    fn add(&mut self, value: &[u8]) -> Result<(), TooMany> {
        let telling =
            |b: &&[u8]| b.iter().all(|b| !b.is_ascii_whitespace() && !b.is_ascii_control() && *b != b'"') && distinct(b) >= MIN_DISTINCT;
        let mut any = false;
        for piece in value.windows(PIECE_LEN).filter(telling) {
            any = true;
            self.pieces.extend(<[u8; PIECE_LEN]>::try_from(piece));
            if self.pieces.len() > MAX_PIECES {
                return Err(TooMany);
            }
        }
        let mixed = value.iter().any(u8::is_ascii_digit) && value.iter().any(u8::is_ascii_alphabetic);
        if !any
            && (value.len() >= PIECE_LEN || mixed)
            && let Some(start) = value.first_chunk::<MIN_REPEAT_LEN>()
        {
            let same = self.whole.entry(*start).or_default();
            if !same.iter().any(|v| v == value) {
                same.push(value.to_vec());
            }
        }
        Ok(())
    }

    fn slot(&self, head: u64) -> (usize, u64) {
        // Fibonacci hashing: the high bits depend on every byte.
        let hash = head.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
        let word = usize::try_from(hash >> 6).unwrap_or(0) & self.filter.len().saturating_sub(1);
        (word, 1 << (hash & 63))
    }

    /// Whether `text` holds a value, or a piece of one.
    pub(super) fn are_in(&self, text: &str) -> bool {
        if self.pieces.is_empty() && self.whole.is_empty() {
            return false;
        }
        let bytes = text.as_bytes();
        bytes.windows(MIN_REPEAT_LEN).enumerate().any(|(at, start)| {
            let Some(head) = head(start) else {
                return false;
            };
            let (word, bit) = self.slot(head);
            self.filter.get(word).is_some_and(|w| w & bit != 0) && self.start_here(bytes.get(at..).unwrap_or_default())
        })
    }

    fn start_here(&self, bytes: &[u8]) -> bool {
        bytes.first_chunk::<PIECE_LEN>().is_some_and(|piece| self.pieces.contains(piece))
            || bytes
                .first_chunk::<MIN_REPEAT_LEN>()
                .and_then(|start| self.whole.get(start))
                .is_some_and(|same| same.iter().any(|v| bytes.starts_with(v)))
    }
}

fn head(bytes: &[u8]) -> Option<u64> {
    bytes.first_chunk::<8>().map(|b| u64::from_le_bytes(*b))
}

fn distinct(bytes: &[u8]) -> u32 {
    let (mut low, mut high) = (0u128, 0u128);
    for b in bytes {
        let bit = 1u128 << (b & 127);
        if *b < 128 { low |= bit } else { high |= bit }
    }
    low.count_ones().saturating_add(high.count_ones())
}
