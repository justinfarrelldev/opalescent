# Expression guard ownership

A weak upgrade falls back to the prior binding with the same name. The guard publishes its selected result only after the fallback is evaluated. The newly bound value still owns its string after overwriting the separate expression result.
