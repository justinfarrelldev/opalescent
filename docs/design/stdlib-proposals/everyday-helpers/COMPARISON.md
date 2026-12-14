# Everyday Helpers Comparison

## Status and scope

Selected: named standard functions. Compare [named standard functions](./standard-functions/proposal.md) against retaining the local helpers and inline checks used today.

## Comparison matrix

| Axis | Standard functions | Existing local code |
|---|---|---|
| **Ergonomics** | ★★★★★ — express the question directly | ★★☆☆☆ — lengths, sentinels and slices |
| **Error-model fit** | ★★★★☆ — predicates cannot fail, but strict transformations can require extra guards on valid empty results | ★★★☆☆ — slicing adds unrelated errors |
| **Opalescent-idiom fit** | ★★★★★ — follows `string_is_blank` and `bytes_count` | ★★★★☆ — ordinary project functions |
| **Implementation effort** | Moderate — native bindings and ownership tests | Low initially; repeated across projects |
| **Extensibility** | ★★★★☆ — shared contracts and tests | ★★★☆☆ — easy to specialize, harder to align |
| **Async readiness** | ★★★★★ — only file size needs `_sync` | ★★★★★ — existing blocking imports stay explicit |

## Analysis

CFC needs a yes/no answer about suffixes, not the suffix itself. The database needs ASCII token rules, not locale-sensitive case conversion. Both benefit from shared operations. Project-specific decisions such as which files to skip or which words are SQL keywords belong in the callers.

## Recommendation

Prefer named functions for the three proposed batches. Keep the existing primitives where the caller genuinely needs a position, slice or count. Strict input checks catch accidental empty data at parsing boundaries, at the cost of checks when chaining transformations.
