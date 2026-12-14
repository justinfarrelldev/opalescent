# Invalid weak target

This project intentionally fails type checking: the imported alias of `weak_ref` cannot observe an inline integer, which has no RC header.
