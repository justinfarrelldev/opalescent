# Owned string assignment

Checks that equal-size interpolation can reuse a mutable binding's old buffer and transfer that reference into the slot without leaking it.
