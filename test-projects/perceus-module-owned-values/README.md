# Static string module value

Cold and cached reads of a module binding containing a string literal must both succeed without attempting to retain a nonexistent RC header.
