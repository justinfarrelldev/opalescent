# Weak guard subjects

Ordinary calls returning `Weak<T>` can be upgraded directly. A fallible call returning `Weak<T>` must first guard its application error, then upgrade the returned handle. The test also verifies that a temporary array expires and its weak handle is released.
