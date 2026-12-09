# Owned array operands

Allocation counters cover fresh nested operands of `push`, `insert`, indexed assignment, and `array_filled`. Nested copy-on-write preserves the shared row; `remove_at` transfers ownership of a managed string without a defensive copy.
