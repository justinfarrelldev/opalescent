# Arrays

`int32[]` is an array of 32-bit integers. Read `.length` for the element count. Positions start at zero. A read can fail with `IndexOutOfBoundsError`, so use `guard` to recover or `propagate` to return the error to your caller.

```opal
##
  Description: Add two scores and print the first one.
##
entry main = f(args: string[]): void errors IndexOutOfBoundsError =>
    let mutable scores: int32[] = []
    scores.push(10)
    scores.push(25)
    let first = propagate scores.at(0)
    print('First of {scores.length}: {first}')
    return void
```

## Choose an operation

| Goal | Example | Result |
| --- | --- | --- |
| Grow a mutable local | [scores.push(10)](../test-projects/array-push/src/main.op) | Changes the binding. |
| Take the last element | [scores.pop()](../test-projects/array-pop/src/main.op) | Removes and returns the final value. Check that the array isn't empty first. |
| Keep the original | [append(scores, value)](../test-projects/array-append/src/main.op) | Import `append` from `standard`. It returns a longer array. |
| Edit in the middle | [insert and remove_at](../test-projects/array-insert-remove-lines/src/main.op) | Both return a new array; `remove_at` also returns the removed value. Handle bounds and allocation failures. |
| Transform or select | [map](../test-projects/array-map/src/main.op), [filter](../test-projects/array-filter/src/main.op) | A new array of callback results or of elements that pass a predicate. |
| Accumulate | [reduce](../test-projects/array-reduce/src/main.op) | A single result, or the initial value for an empty array. |
| Combine two arrays | [zip](../test-projects/array-zip/src/main.op) | Pairs with `first` and `second` fields, ending at the shorter array. |

## Rows and columns

An `int32[][]` contains arrays, not a rectangular matrix. Rows can differ in length. In the [nested array example](../test-projects/array-double/src/main.op), read the row first, then the element. Each read can fail independently.

```opal
let grid: int32[][] = [[1, 2], [3]]
let row = propagate grid.at(1)
let cell = propagate row.at(0)
```

For a fixed-width board, [Game of Life](../test-projects/game-of-life-full/src/board.op) instead stores one flat array with index `y * width + x`.

See the [library reference](../STDLIB.md#arrays-and-collections) for signatures and the [memory model](../language-spec/requirements/memory-model.md) for storage reuse and borrowing.
