# Non-overlapping heap borrows

Separate allocations can be borrowed together, including one mutable and one readonly reference. This counters over-conservative rejection of all pairs with the same type.
