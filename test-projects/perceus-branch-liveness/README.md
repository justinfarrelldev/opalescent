# Branch-local reuse of outer owners

An allocation in a taken branch may recycle an outer array after that branch's last read. The untaken path and an owner read after the join both retain their original storage.
