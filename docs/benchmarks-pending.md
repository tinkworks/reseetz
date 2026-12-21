# Not yet measured

Claims with no number until a row in [benchmarks.md](benchmarks.md) backs them.

This file holds only independent `- ` bullets: no tables, headings or text whose meaning depends
on order. `.gitattributes` gives it `merge=union`, so two PRs that each add a bullet merge without
a conflict, and union keeps both sides' lines, which is only safe for that shape. When a claim gets
a row, delete its bullet.

The template's own bullets were deleted with its measurement rows.
- CI time of the `test` job with `--features postgres` (data layer on pgmem) against without, and what the `integration` service job costs.
- Receipts per second with many exchanges at once, now that each receipt waits for one full flush under the chain lock (B3), and whether group commit is needed.
