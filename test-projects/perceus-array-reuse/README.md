# Perceus array reuse

This fixture exercises same-layout array reconstruction after the last use of an owned local. A parenthesized alias observes the second array, so its storage cannot be reused. The final array has a different capacity and also needs a fresh allocation.

The Rust integration harness checks the output and verifies that four literals make exactly three allocations, all freed at exit.
