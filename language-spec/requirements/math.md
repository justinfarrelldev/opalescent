# Numeric expressions

Without a narrower context, integer literals default to `int64` and floating-point literals to `float64`. Use `let count: int32 = 42` or `42 as int32` to specify a width. For mixed types, make the conversion explicit rather than relying on implicit narrowing. See the [cast examples](../../test-projects/cast-safety/) and [checked conversions](../../STDLIB.md#checked-numeric-conversions).

## Operator precedence

The [parser table](../../src/parser/precedence.rs) ranks these binary operators from tightest to loosest:

| Group | Operators |
| --- | --- |
| Power | `^` (right associative) |
| Multiplicative | `*`, `/`, `%` |
| Additive | `+`, `-` |
| Shifts | `bshl`, `bshr`, `bushr` |
| Cast | `as` |
| Comparison | `<`, `<=`, `>`, `>=` |
| Equality | `is`, `is not` |
| Bitwise, in descending order | `band`, then `bxor`, then `bor` |
| Logical, in descending order | `and`, then `xor`, then `or` |

Use parentheses to make grouping explicit, especially for a negative base raised to a power. Boolean negation is `not`; bitwise complement is `bnot`. Assignment (`=`) is a statement, not a chainable expression.

Parsing an operator doesn't guarantee every operand type can be lowered. Don't depend on implicit wrapping, shift masking or a particular diagnostic for overflow or division by zero. Check divisors and ranges before arithmetic when inputs are not constrained.
