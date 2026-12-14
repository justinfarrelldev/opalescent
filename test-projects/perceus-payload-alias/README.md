# Exclusive heap borrows

This project intentionally fails checking. The two arguments use different local names but point to the same array, so their mutable and readonly borrows overlap.
