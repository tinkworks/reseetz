//! How a multiplexed stream names its target.
//!
//! The client sends an HTTP/2 extended CONNECT (RFC 8441) with `:protocol` = [`PROTOCOL`] and
//! `:path` = `/tcp/{host}/{port}`, with the host percent-encoded (so `::1` is `%3A%3A1`). Once the
//! server answers 200, the stream's DATA frames carry the raw TCP bytes, as with `WebSockets` over
//! HTTP/2. The server also accepts a classic HTTP/2 CONNECT (RFC 9113 §8.5) whose `:authority` is
//! the target, so standard tooling can use it as a TCP proxy.
//!
//! The URI shape follows the template idea of the IETF connect-tcp draft
//! (draft-ietf-httpbis-connect-tcp), but this isn't that protocol: connect-tcp frames bytes in
//! capsules and is still a draft. A private token keeps the two from being confused.
// The path comes off the network: size and index math is checked (AGENTS.md, 32-bit targets).
#![deny(clippy::arithmetic_side_effects)]

/// The `:protocol` pseudo-header value for an reseetz tunnel stream.
pub const PROTOCOL: &str = "reseetz-tunnel";

const PREFIX: &str = "/tcp/";

/// `/tcp/{host}/{port}` for `host` (the brackets around an IPv6 literal are dropped) and `port`.
pub fn path(host: &str, port: u16) -> String {
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    let mut out = String::with_capacity(PREFIX.len().saturating_add(host.len()).saturating_add(8));
    out.push_str(PREFIX);
    for b in host.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out.push('/');
    out.push_str(&port.to_string());
    out
}

/// Inverse of [`path`]: the target `(host, port)`, or `None` if the path isn't one. A host with a
/// bracket is refused: no name or unbracketed IP literal has one, and [`path`] never encodes one
/// for an IPv6 literal.
pub fn parse_path(path: &str) -> Option<(String, u16)> {
    let rest = path.strip_prefix(PREFIX)?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (host, port) = rest.split_once('/')?;
    let port = port.parse::<u16>().ok().filter(|p| *p != 0)?;
    let host = percent_decode(host)?;
    if host.is_empty() || host.contains(['[', ']']) {
        return None;
    }
    Some((host, port))
}

/// `host:port` (or `[v6]:port`) into its parts, for `--target` and CONNECT authorities.
pub fn split_target(target: &str) -> Option<(String, u16)> {
    let (host, port) = crate::allow::split_host_port(target)?;
    let port = port.parse::<u16>().ok().filter(|p| *p != 0)?;
    if host.is_empty() {
        return None;
    }
    Some((host.to_string(), port))
}

fn percent_decode(s: &str) -> Option<String> {
    let mut bytes = s.bytes();
    let mut out = Vec::with_capacity(s.len());
    while let Some(b) = bytes.next() {
        match b {
            b'%' => out.push(unhex(bytes.next()?, bytes.next()?)?),
            b'/' => return None,
            b => out.push(b),
        }
    }
    String::from_utf8(out).ok()
}

/// The byte a `%XY` escape names, from its two hex digits (either case); `None` if one isn't.
fn unhex(hi: u8, lo: u8) -> Option<u8> {
    fn digit(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => b.checked_sub(b'0'),
            b'a'..=b'f' => b.checked_sub(b'a')?.checked_add(10),
            b'A'..=b'F' => b.checked_sub(b'A')?.checked_add(10),
            _ => None,
        }
    }
    digit(hi)?.checked_mul(16)?.checked_add(digit(lo)?)
}

/// Kani proofs (docs/verification.md): the arithmetic on network input, for every value of the
/// bytes under test. A harness feeds only the bytes it is about to a small function; the whole
/// parser over a symbolic buffer (UTF-8 checks, allocation, `format!`) would not finish. Run with
/// `scripts/verify.sh kani reseetz-tunnel`.
#[cfg(kani)]
mod proofs {
    use super::*;

    /// Every pair of bytes after a `%`: two hex digits decode to the byte they spell (the
    /// checked math never refuses a valid escape), anything else is refused, nothing panics.
    #[kani::proof]
    fn unhex_decodes_exactly_the_hex_pairs() {
        let (hi, lo): (u8, u8) = (kani::any(), kani::any());
        let value = |b: u8| char::from(b).to_digit(16);
        let want = value(hi).zip(value(lo)).map(|(h, l)| u8::try_from(h * 16 + l).expect("two hex digits fit a byte"));
        assert_eq!(unhex(hi, lo), want);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Found by the `tunnel_path` fuzz target: `%5Bz/67` decoded to `[z`, which `path` encoded as
    // `z` (it trimmed every leading `[`), so the stream named a different host than it was given.
    #[test]
    fn a_bracket_in_a_decoded_host_is_refused() {
        assert_eq!(parse_path("/tcp/%5Bz/67"), None);
        assert_eq!(parse_path("/tcp/%5B%3A%3A1%5D/67"), None);
        assert_eq!(parse_path("/tcp/a%5Db/67"), None);
    }

    #[test]
    fn path_drops_one_matched_pair_of_brackets_only() {
        assert_eq!(path("[::1]", 80), "/tcp/%3A%3A1/80");
        assert_eq!(path("[[x]]", 80), "/tcp/%5Bx%5D/80");
        assert_eq!(path("[x", 80), "/tcp/%5Bx/80");
    }

    #[test]
    fn paths_round_trip_names_and_ip_literals() {
        assert_eq!(path("db.internal", 5432), "/tcp/db.internal/5432");
        assert_eq!(path("[::1]", 80), "/tcp/%3A%3A1/80");
        assert_eq!(path("2001:db8::1", 443), "/tcp/2001%3Adb8%3A%3A1/443");
        for (h, p) in [("db.internal", 5432), ("::1", 80), ("10.0.0.1", 1), ("a_b~c", 65535)] {
            assert_eq!(parse_path(&path(h, p)), Some((h.to_string(), p)));
        }
        assert_eq!(parse_path("/tcp/host/22/"), Some(("host".into(), 22)));
    }

    #[test]
    fn rejects_paths_that_are_not_targets() {
        for bad in
            ["/", "/tcp/", "/tcp/host", "/tcp/host/0", "/tcp/host/x", "/tcp//80", "/tcp/a%2/80", "/tcp/a%FF/80", "/udp/h/1", "/tcp/a/b/80"]
        {
            assert_eq!(parse_path(bad), None, "{bad}");
        }
        // `from_str_radix` alone would take a sign: `%+F` is not an escape.
        assert_eq!(parse_path("/tcp/a%+F/80"), None);
    }

    #[test]
    fn splits_targets() {
        assert_eq!(split_target("db:5432"), Some(("db".into(), 5432)));
        assert_eq!(split_target("[::1]:80"), Some(("::1".into(), 80)));
        assert_eq!(split_target("db"), None);
        assert_eq!(split_target("db:0"), None);
        assert_eq!(split_target(":80"), None);
    }

    /// Property tests (tear-pbt). A failure prints a `PBT_REPLAY=tpbt2_...` line that replays it.
    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        /// Any host without a bracket (any Unicode, `%`, `/`, spaces) and any non-zero port
        /// survive the round trip.
        #[test]
        fn path_round_trips() {
            let host = gens::string().min_len(1).max_len(40).filter(|h: &String| !h.contains(['[', ']']));
            property((host, gens::u16_range(1..=u16::MAX)), |_cx, (host, port): (String, u16)| {
                prop_assert_eq!(parse_path(&path(&host, port)), Some((host.clone(), port)));
            })
            .check();
        }

        /// Arbitrary input never panics, and whatever parses re-encodes to something that parses
        /// to the same target.
        #[test]
        fn parse_path_is_total_and_canonical() {
            let input = gens::one_of(vec![
                gens::string().max_len(60),
                gens::string().max_len(40).map(|s| format!("/tcp/{s}")),
                gens::tuple((gens::string().max_len(20), gens::u32_range(0..=70_000))).map(|(h, p)| format!("/tcp/{h}/{p}")),
                // A percent-escape first, so encoded brackets, slashes and bytes reach the decoder.
                gens::tuple((gens::u32_range(0..=255), gens::string().max_len(10), gens::u32_range(1..=70_000)))
                    .map(|(b, h, p)| format!("/tcp/%{b:02X}{h}/{p}")),
            ]);
            property(input, |cx, input: String| {
                if let Some((host, port)) = parse_path(&input) {
                    cx.collect("parsed");
                    prop_assert_eq!(parse_path(&path(&host, port)), Some((host.clone(), port)), "from {input:?}");
                }
            })
            .check();
        }
    }
}
