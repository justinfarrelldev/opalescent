# Perceus string reuse

This project renders a second interpolation into a dead, exact-size buffer. It also keeps a weak handle to another buffer and verifies that replacing that value expires the handle rather than changing what it observes. The integration harness checks both output and allocation counts.
