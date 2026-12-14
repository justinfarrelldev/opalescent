# Overlapping borrow rejection

This project intentionally fails type checking. One call simultaneously takes a mutable reference and a read-only reference to the same caller binding.
