# Second-class function parameters

The ordinary application ABI passes the caller's original slot for `ref` and `mutable ref`. The integration test checks that the scalar becomes 42 and that reading the array through `ref` does not allocate a copy.
