//! The restricted CBOR profile of `docs/receipt.md`: a strict encoder and decoder.
//!
//! Only unsigned integers, definite-length byte and text strings, arrays, and maps with
//! ascending unsigned-integer keys, every argument in shortest form and at most
//! [`MAX_NESTING`](crate::MAX_NESTING) containers deep. Everything else — negative integers,
//! tags, floats, simple values, indefinite lengths, non-integer or repeated or unordered keys,
//! non-shortest heads, invalid UTF-8, bytes after the item — is a rejection. Lengths are
//! checked against the remaining input before anything is allocated for them.

use crate::Error;

pub(crate) const UINT_BASE: u8 = 0x00;
pub(crate) const BYTES_BASE: u8 = 0x40;
pub(crate) const TEXT_BASE: u8 = 0x60;
pub(crate) const ARRAY_BASE: u8 = 0x80;
pub(crate) const MAP_BASE: u8 = 0xa0;

pub(crate) fn len64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Writes a head (major type in `base`, argument `n`) in shortest form.
pub(crate) fn write_head(out: &mut Vec<u8>, base: u8, n: u64) {
    if let Ok(b) = u8::try_from(n) {
        if b < 24 {
            out.push(base | b);
        } else {
            out.push(base | 0x18);
            out.push(b);
        }
    } else if let Ok(v) = u16::try_from(n) {
        out.push(base | 0x19);
        out.extend(v.to_be_bytes());
    } else if let Ok(v) = u32::try_from(n) {
        out.push(base | 0x1a);
        out.extend(v.to_be_bytes());
    } else {
        out.push(base | 0x1b);
        out.extend(n.to_be_bytes());
    }
}

pub(crate) fn write_uint(out: &mut Vec<u8>, n: u64) {
    write_head(out, UINT_BASE, n);
}

pub(crate) fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    write_head(out, BYTES_BASE, len64(bytes.len()));
    out.extend(bytes);
}

pub(crate) fn write_text(out: &mut Vec<u8>, text: &str) {
    write_head(out, TEXT_BASE, len64(text.len()));
    out.extend(text.as_bytes());
}

/// One decoded item of the restricted profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Uint(u64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Item>),
    Map(Vec<(u64, Item)>),
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        let (head, tail) = self.rest.split_at_checked(n).ok_or(Error::Truncated)?;
        self.rest = tail;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        self.take(1)?.first().copied().ok_or(Error::Truncated)
    }

    /// An item head: major type and argument, the argument in its shortest form.
    fn head(&mut self) -> Result<(u8, u64), Error> {
        let first = self.byte()?;
        let major = first.checked_shr(5).unwrap_or(0);
        let info = first & 31;
        let (n, min) = match info {
            0..=23 => (u64::from(info), 0),
            24 => (u64::from(self.byte()?), 24),
            25 => {
                let bytes: [u8; 2] = self.take(2)?.try_into().map_err(|_| Error::Truncated)?;
                (u64::from(u16::from_be_bytes(bytes)), 256)
            }
            26 => {
                let bytes: [u8; 4] = self.take(4)?.try_into().map_err(|_| Error::Truncated)?;
                (u64::from(u32::from_be_bytes(bytes)), 65_536)
            }
            27 => {
                let bytes: [u8; 8] = self.take(8)?.try_into().map_err(|_| Error::Truncated)?;
                (u64::from_be_bytes(bytes), 4_294_967_296)
            }
            _ => return Err(Error::IndefiniteOrReservedArgument),
        };
        if n < min {
            return Err(Error::NonShortestHead);
        }
        Ok((major, n))
    }

    fn remaining(&self) -> u64 {
        u64::try_from(self.rest.len()).unwrap_or(u64::MAX)
    }

    fn size(&self, n: u64) -> Result<usize, Error> {
        // A length claiming more than the remaining input is a rejection here, before the
        // caller allocates for those bytes.
        if n > self.remaining() {
            return Err(Error::Truncated);
        }
        usize::try_from(n).map_err(|_| Error::Truncated)
    }

    /// `containers` is how many arrays and maps enclose this item.
    fn item(&mut self, containers: u8) -> Result<Item, Error> {
        let (major, n) = self.head()?;
        if matches!(major, 4 | 5) && containers >= crate::MAX_NESTING {
            return Err(Error::NestingTooDeep);
        }
        match major {
            0 => Ok(Item::Uint(n)),
            2 => Ok(Item::Bytes(self.take(self.size(n)?)?.to_vec())),
            3 => Ok(Item::Text(String::from_utf8(self.take(self.size(n)?)?.to_vec()).map_err(|_| Error::InvalidUtf8)?)),
            4 => {
                // Each element takes at least one byte, so a count beyond the remaining
                // input can never decode; reject it before allocating element by element.
                if n > self.remaining() {
                    return Err(Error::Truncated);
                }
                let next = containers.checked_add(1).ok_or(Error::NestingTooDeep)?;
                let mut items = Vec::new();
                for _ in 0..n {
                    items.push(self.item(next)?);
                }
                Ok(Item::Array(items))
            }
            5 => {
                // Each entry takes at least two bytes (a key and a value).
                if n.checked_mul(2).is_none_or(|need| need > self.remaining()) {
                    return Err(Error::Truncated);
                }
                let next = containers.checked_add(1).ok_or(Error::NestingTooDeep)?;
                let mut entries: Vec<(u64, Item)> = Vec::new();
                for _ in 0..n {
                    let (kmajor, key) = self.head()?;
                    if kmajor != 0 {
                        return Err(Error::MapKeyNotUnsignedInt);
                    }
                    if let Some((prev, _)) = entries.last() {
                        if *prev == key {
                            return Err(Error::DuplicateMapKey);
                        }
                        if *prev > key {
                            return Err(Error::UnorderedMapKey);
                        }
                    }
                    entries.push((key, self.item(next)?));
                }
                Ok(Item::Map(entries))
            }
            _ => Err(Error::UnsupportedMajorType),
        }
    }
}

/// Decodes exactly one item, with nothing after it.
pub(crate) fn decode(bytes: &[u8]) -> Result<Item, Error> {
    let mut reader = Reader { rest: bytes };
    let item = reader.item(0)?;
    if reader.rest.is_empty() { Ok(item) } else { Err(Error::TrailingBytes) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nesting_counts_containers_from_the_item_itself() {
        let nest = |n: usize| {
            let mut bytes = vec![0x81; n.saturating_sub(1)];
            bytes.push(0x80);
            bytes
        };
        assert!(decode(&nest(4)).is_ok(), "4 containers inside each other");
        assert_eq!(decode(&nest(5)), Err(Error::NestingTooDeep), "5 containers inside each other");
        // A map counts as a container too, and so does an empty one.
        assert!(decode(&[0x81, 0x81, 0x81, 0xa0]).is_ok());
        assert!(decode(&[0x81, 0x81, 0x81, 0xa1, 0x00, 0x00]).is_ok(), "the 4th container holds only an integer");
        assert_eq!(decode(&[0x81, 0x81, 0x81, 0xa1, 0x00, 0x80]), Err(Error::NestingTooDeep));
        assert_eq!(decode(&[0x81, 0x81, 0x81, 0x81, 0x80]), Err(Error::NestingTooDeep));
    }

    #[test]
    fn heads_outside_the_profile_are_rejected() {
        for (name, bytes) in [
            ("non-shortest integer", vec![0x18, 0x01]),
            ("indefinite array", vec![0x9f, 0xff]),
            ("tag", vec![0xc0, 0x00]),
            ("half float", vec![0xf9, 0x00, 0x00]),
            ("simple value", vec![0xf5]),
            ("negative integer", vec![0x20]),
            ("text map key", vec![0xa1, 0x61, 0x61, 0x00]),
            ("duplicate map key", vec![0xa2, 0x01, 0x00, 0x01, 0x00]),
            ("unsorted map keys", vec![0xa2, 0x02, 0x00, 0x01, 0x00]),
            ("invalid UTF-8", vec![0x61, 0xff]),
        ] {
            assert!(decode(&bytes).is_err(), "{name} was accepted");
        }
    }
}
