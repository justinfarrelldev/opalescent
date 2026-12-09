# Perceus array assignment

Each loop iteration reads the old destination while evaluating the right-hand side, then replaces it with a same-layout array. The RC harness checks both the resulting values and that the loop consumes only the original allocation.
