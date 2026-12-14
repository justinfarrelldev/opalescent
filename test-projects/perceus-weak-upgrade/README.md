# Weak upgrades

`weak_ref` does not retain its array. `guard` upgrades a live weak handle to an owned array and takes the `else` branch after the referent dies. An alias of the weak handle stays valid, but neither handle keeps either array alive.
