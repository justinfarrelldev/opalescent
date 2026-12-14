# Missing `mutable ref` at the call site

This project **must fail to compile**. The call passes `greeting` by value. A mutable borrow needs both a mutable binding and `mutable ref greeting` at the call site. Compare the [working borrow example](../perceus-borrowed-parameters/src/main.op).
