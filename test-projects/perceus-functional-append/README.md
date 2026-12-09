# Functional append reuse

Dead, unique arrays with spare capacity can donate their storage to `append`. A live alias must still see the original length and contents. Allocation counters distinguish the two paths.
