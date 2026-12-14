# Observable allocation fallback

A weak observer blocks destructive reuse and can still upgrade its original object until the original owning scope exits. Covers `append`, array literals, and interpolation.
