# Weak references to records

An observed record cannot donate its storage to an update. The weak handle still sees the original record while it is owned and expires when another record's last strong owner exits.
