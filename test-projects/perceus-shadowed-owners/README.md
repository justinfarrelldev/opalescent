# Shadowed owners

Nested and same-scope declarations retain separate ownership. Returning the inner binding transfers only that slot; the hidden outer allocation is still reclaimed. The alternative control-flow path still reads the outer value.
