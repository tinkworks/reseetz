//! Looking for found values in the parts erk found nothing in (docs/erk.md, "What hides a part").

use std::collections::{BTreeSet, HashMap, HashSet};

use super::view::{MAX_NESTING, decode_body};

/// The shortest found value that is looked for in the other parts, in bytes, and the length of the pieces
/// it is looked for by, so that a repeat that was clipped is seen too. It is erk's own shortest enrolled
/// secret (`MIN_SECRET_LEN` in erk-scan): below it a value is too common to tell a secret from other
/// text. A shorter value hides its own part only.
pub const MIN_REPEAT_LEN: usize = 16;
/// The most distinct found values, as erk reported them.
pub const MAX_VALUES: usize = 10_000;
/// The most pieces of [`MIN_REPEAT_LEN`] bytes the found values may have together. It bounds the memory.
pub const MAX_PIECES: usize = 4_194_304;
/// A piece with fewer distinct bytes than this (`----------------`) says nothing about a secret.
const MIN_DISTINCT: u32 = 6;

/// How much of a value with no telling piece is looked for. It bounds the work at each position of a text.
const MAX_WHOLE: usize = 256;
/// How many bytes the filter reads.
const HEAD: usize = 8;

/// More than [`MAX_VALUES`] values or [`MAX_PIECES`] pieces.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TooMany;

/// The values to look for. One pass over a text finds any of them, however many there are.
#[derive(Default)]
pub(super) struct Values {
    pieces: HashSet<[u8; MIN_REPEAT_LEN]>,
    /// Values with no piece that says enough (words with spaces between), by their first bytes: looked for
    /// up to [`MAX_WHOLE`]. Each list is sorted and no value in it starts with another.
    whole: HashMap<[u8; MIN_REPEAT_LEN], Vec<Vec<u8>>>,
    /// One bit for the hash of the first [`HEAD`] bytes of everything above, so nearly every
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
        for same in values.whole.values_mut() {
            same.sort_unstable();
            // Sorted, a value stands right before the ones that start with it, and it finds them too.
            same.dedup_by(|longer, shorter| longer.starts_with(shorter));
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
        for piece in value.windows(MIN_REPEAT_LEN).filter(telling) {
            any = true;
            self.pieces.extend(<[u8; MIN_REPEAT_LEN]>::try_from(piece));
            if self.pieces.len() > MAX_PIECES {
                return Err(TooMany);
            }
        }
        if !any && let Some(start) = value.first_chunk::<MIN_REPEAT_LEN>() {
            let value = value.get(..MAX_WHOLE).unwrap_or(value);
            self.whole.entry(*start).or_default().push(value.to_vec());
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
        bytes.first_chunk::<MIN_REPEAT_LEN>().is_some_and(|start| {
            self.pieces.contains(start)
                || self.whole.get(start).is_some_and(|same| {
                    // The one value `bytes` can start with is the last that sorts at or before it.
                    let after = same.partition_point(|v| v.as_slice() <= bytes);
                    after.checked_sub(1).and_then(|at| same.get(at)).is_some_and(|v| bytes.starts_with(v))
                })
        })
    }
}

fn head(bytes: &[u8]) -> Option<u64> {
    bytes.first_chunk::<HEAD>().map(|b| u64::from_le_bytes(*b))
}

fn distinct(bytes: &[u8]) -> u32 {
    let (mut low, mut high) = (0u128, 0u128);
    for b in bytes {
        let bit = 1u128 << (b & 127);
        if *b < 128 { low |= bit } else { high |= bit }
    }
    low.count_ones().saturating_add(high.count_ones())
}
