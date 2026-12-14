# Owned array parameters

An owned array argument uses the same RC payload in the callee, including when it is returned and assigned back to the caller's binding. The integration test also passes a temporary argument and verifies exactly two allocations, both freed.
