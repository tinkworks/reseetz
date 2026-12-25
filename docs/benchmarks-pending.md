# Not yet measured

Claims with no number until a row in [benchmarks.md](benchmarks.md) backs them.

This file holds only independent `- ` bullets: no tables, headings or text whose meaning depends
on order. `.gitattributes` gives it `merge=union`, so two PRs that each add a bullet merge without
a conflict, and union keeps both sides' lines, which is only safe for that shape. When a claim gets
a row, delete its bullet.

The template's own bullets were deleted with its measurement rows.
- Receipts per second with many exchanges at once on macOS (`M1`), where each receipt waits for one `F_FULLFSYNC` under the chain lock (B3), and whether group commit is needed there. On `M3` (Linux) it is not (B21, B23).
