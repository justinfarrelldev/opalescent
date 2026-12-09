# Owned product lifetimes

This project returns a product through an array, takes a second alias, and reads an array field. It also returns a borrowed field after the product owning it has gone out of scope, then allocates a competing same-size array. The RC harness checks that the two arrays remain distinct and all allocations are reclaimed.
