//! Tunnel stream paths and `host:port` targets: no input panics, and a parsed path encodes back
//! to one that parses to the same target.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reseetz_tunnel::target::{parse_path, path, split_target};

fuzz_target!(|input: &str| {
    if let Some((host, port)) = parse_path(input) {
        assert!(!host.is_empty() && port != 0);
        assert_eq!(parse_path(&path(&host, port)), Some((host, port)));
    }
    if let Some((host, port)) = split_target(input) {
        assert!(!host.is_empty() && port != 0);
    }
});
