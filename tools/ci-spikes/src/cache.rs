//! A verdict store keyed by input key. The rules that make serving from it sound:
//!
//! 1. Only a pass is served. A recorded failure never answers a lookup (a failure may be flaky
//!    or environmental; rerunning costs time, not correctness).
//! 2. A key's pass is served only while no failure has been recorded for the same key since:
//!    a later failure on identical inputs means the pass may have been luck (a flaky test), so
//!    the key is poisoned until a human or main's CI clears it.
//! 3. A pass is only ever recorded by a run that executed the checks (never by a cache hit, so
//!    a wrong entry can't copy itself forward), and only from a trusted writer.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The checks ran.
    Executed,
    /// The answer came from this cache.
    CacheHit,
}

#[derive(Default)]
pub struct ResultCache {
    entries: HashMap<[u8; 32], Entry>,
}

#[derive(Default, Clone, Copy)]
struct Entry {
    passed: bool,
    poisoned: bool,
}

impl ResultCache {
    /// Records a verdict. Cache hits and untrusted writers are ignored; a failure after a pass
    /// on the same key poisons it.
    pub fn record(&mut self, key: [u8; 32], v: Verdict, source: Source, trusted: bool) {
        if source != Source::Executed || !trusted {
            return;
        }
        let e = self.entries.entry(key).or_default();
        match v {
            Verdict::Pass => e.passed = true,
            Verdict::Fail => e.poisoned |= e.passed,
        }
    }

    /// `Some(Pass)` when a trusted run passed on exactly these inputs and nothing has failed on
    /// them since; `None` means "run the checks".
    #[must_use]
    pub fn lookup(&self, key: &[u8; 32]) -> Option<Verdict> {
        self.entries.get(key).filter(|e| e.passed && !e.poisoned).map(|_| Verdict::Pass)
    }

    /// Clears a poisoned key (after a human looked at the flake, or main's CI went green on it).
    pub fn clear(&mut self, key: &[u8; 32]) {
        self.entries.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(n: u8) -> [u8; 32] {
        [n; 32]
    }

    #[test]
    fn a_failure_after_a_pass_poisons_the_key() {
        let mut c = ResultCache::default();
        c.record(k(1), Verdict::Pass, Source::Executed, true);
        assert_eq!(c.lookup(&k(1)), Some(Verdict::Pass));
        c.record(k(1), Verdict::Fail, Source::Executed, true);
        assert_eq!(c.lookup(&k(1)), None);
        c.record(k(1), Verdict::Pass, Source::Executed, true);
        assert_eq!(c.lookup(&k(1)), None, "a later pass doesn't clear the poison");
        c.clear(&k(1));
        assert_eq!(c.lookup(&k(1)), None);
    }

    /// Model test (tear): any sequence of executed and cache-hit runs, trusted and untrusted
    /// writers, flaky results and clears over a few keys. After every step: a lookup serves a
    /// pass exactly when some trusted executed run passed on that key since its last clear and no
    /// trusted executed run failed on it after that pass. Checked against the history of
    /// actions, not a copy of the cache's own state.
    mod model {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        #[derive(Clone, Debug)]
        enum Act {
            Record { key: u8, pass: bool, hit: bool, trusted: bool },
            Clear(u8),
        }

        fn acts() -> Gen<Vec<Act>> {
            let rec = gens::tuple((gens::u8_range(0..=3), gens::u8_range(0..=9), gens::u8_range(0..=9), gens::u8_range(0..=9)))
                .map(|(key, p, h, t)| Act::Record { key, pass: p < 7, hit: h < 2, trusted: t < 8 });
            let act = gens::frequency([(9, rec), (1, gens::u8_range(0..=3).map(Act::Clear))]);
            gens::vec(act, 0..=60)
        }

        #[test]
        fn serves_a_pass_exactly_when_the_history_allows_it() {
            property(acts(), |cx, acts: Vec<Act>| {
                let mut c = ResultCache::default();
                let mut history: Vec<Act> = Vec::new();
                for act in acts {
                    match act {
                        Act::Record { key, pass, hit, trusted } => c.record(
                            k(key),
                            if pass { Verdict::Pass } else { Verdict::Fail },
                            if hit { Source::CacheHit } else { Source::Executed },
                            trusted,
                        ),
                        Act::Clear(key) => c.clear(&k(key)),
                    }
                    history.push(act);
                    for key in 0..=3u8 {
                        // Trusted executed records for `key` since its last clear, in order.
                        let since: Vec<bool> = history
                            .iter()
                            .rev()
                            .take_while(|a| !matches!(a, Act::Clear(x) if *x == key))
                            .filter_map(|a| match a {
                                Act::Record { key: x, pass, hit: false, trusted: true } if *x == key => Some(*pass),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                        let first_pass = since.iter().position(|p| *p);
                        let expect = first_pass.is_some_and(|i| since[i..].iter().all(|p| *p));
                        if first_pass.is_some() && !expect {
                            cx.collect("poisoned by a later failure");
                        }
                        if history.iter().any(|a| matches!(a, Act::Record { key: x, pass: true, hit: true, .. } if *x == key)) && !expect {
                            cx.collect("a cache-hit pass was not recorded");
                        }
                        prop_assert_eq!(c.lookup(&k(key)).is_some(), expect, "key {key} after {history:?}");
                    }
                }
            })
            .cover("poisoned by a later failure", 5.0)
            .cover("a cache-hit pass was not recorded", 5.0)
            .check();
        }
    }
}
