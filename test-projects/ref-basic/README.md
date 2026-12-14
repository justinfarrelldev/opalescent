# Missing `ref` at the call site

This project **must fail to compile**. `print_ref_value(number)` passes a value where the parameter requires `ref number`. Compare the [working borrow example](../perceus-borrowed-parameters/src/main.op).
