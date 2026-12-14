# Unsafe boundaries

The workspace sets `unsafe_code = "forbid"` (`[workspace.lints.rust]`), and that stays the default.
When `unsafe` is unavoidable (FFI, mmap, signal masks, zero-copy buffers), it goes in a **boundary
crate**: a thin crate listed in `allow` of the rule `unsafe` in `repo-rules.toml`. Nothing else uses
`unsafe`, and nobody scatters `#[allow]`s or drops the workspace lints to get there.

There is none yet; the template's example was stripped (docs/strip.md).

## Making a boundary crate

1. **Lints.** `[lints] workspace = true` can't be used: `forbid` can't be relaxed from inside the
   crate, and Cargo doesn't let a crate inherit the workspace lints and override one. So the crate
   repeats every workspace lint in its own `[lints.rust]` / `[lints.clippy]`, lowers
   `unsafe_code` to `deny`, and adds the boundary lints:

   ```toml
   [lints.rust]
   unsafe_code = "deny"            # workspace: forbid; modules opt in below
   unsafe_op_in_unsafe_fn = "deny" # an unsafe fn body still needs unsafe blocks
   # ...every other [workspace.lints.rust] entry, unchanged

   [lints.clippy]
   undocumented_unsafe_blocks = "deny"    # every unsafe block has a `// SAFETY:` comment
   multiple_unsafe_ops_per_block = "deny" # one operation per block, so each comment covers one
   missing_safety_doc = "deny"            # every pub unsafe fn documents `# Safety`
   # ...every other [workspace.lints.clippy] entry, unchanged
   ```

   Copy the `repeats_every_workspace_lint` test from the example's `lib.rs`: it fails when the
   workspace gains a lint the crate doesn't repeat.

2. **Scope.** Only the module that needs it says `#![expect(unsafe_code, reason = "...")]`; the rest of the crate
   stays under `deny`. Wrap the unsafe in a safe API and keep logic (parsing, state machines,
   policy) in safe crates, so most code and nearly all tests never touch the boundary.

3. **SAFETY comments.** Each block says why it holds, in terms of invariants the safe wrapper
   enforces (bounds checked just above, a length tracked in a field), not what the call does.

4. **Optional platform APIs.** Look up the symbol or selector first (`dlsym`,
   `respondsToSelector:`) and turn a missing API into a typed `Unavailable` error, never a crash.

5. **Miri.** Keep pure-Rust unsafe (ring buffers, pointer arithmetic over mapped memory) in a
   module whose tests don't need the foreign call, and run its tests under
   Miri in CI: a workflow that runs `cargo +nightly miri test --locked -p <crate>` when the
   crate changes, and nightly. Miri can't call FFI or reach
   the file system: mark such tests `#[cfg_attr(miri, ignore = "...")]`. Run it locally with
   `rustup toolchain install nightly --component miri` then
   `cargo +nightly miri test -p <crate>`. For FFI-heavy crates, AddressSanitizer
   (`RUSTFLAGS=-Zsanitizer=address`, nightly, Linux) is the complement.

6. **List it.** Add `<crate directory>/**`, with the reason it needs `unsafe`, to `allow` of the rule
   `unsafe` in `repo-rules.toml`, in the same PR. It is the only list. `scripts/check-unsafe.sh` (CI's
   `static` job and the pre-push gate) fails on `unsafe` or an `unsafe_code` opt-out outside the
   listed crates, and on a listed crate that doesn't exist, uses no `unsafe` or lacks a boundary lint
   (`unsafe_op_in_unsafe_fn`, `undocumented_unsafe_blocks`, `multiple_unsafe_ops_per_block`).
