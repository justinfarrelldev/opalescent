# Iterative destruction of nominal objects

Builds 32,768 parent records whose array fields own the previous records. The counter harness checks that the whole record/array chain is reclaimed without recursive drops.
