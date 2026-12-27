# Small database: one engine, three interfaces

This is a fresh copy of `small-database`, not an extension of the mutation-only endpoint. The application and tests are written in Opalescent. The REPL, TCP sessions and `POST /query` use one query engine. The server runs both listeners and the database owner on one local executor.

## Run

```sh
opal test
opal run
opal build
./target/program data.odb
./target/program --serve data.odb
```

The default is the interactive REPL. `HELP;` lists commands. `db*>` means unsaved changes. `SAVE;` serializes the current revision and replaces the configured snapshot atomically. `LOAD;` discards unsaved changes only after a complete candidate validates. A fresh process opens an existing snapshot or starts empty for a new path. `QUIT;` and EOF never save automatically. Atomic replacement is not a power-loss durability guarantee. Do not run multiple writers against the same path.

`--serve` instead binds two private IPv4 loopback ports chosen by the OS. Use the actual addresses printed at startup. For example, if it reports `TCP 127.0.0.1:42001` and `HTTP http://127.0.0.1:42002/query`, use a second shell:

```sh
./target/program --client 127.0.0.1:42001 'CREATE TABLE users (id INT, name TEXT);'
./target/program --client 127.0.0.1:42001 "INSERT INTO users VALUES (42, 'Justin');"
./target/program --client 127.0.0.1:42001 'SELECT * FROM users;'
./target/program --client 127.0.0.1:42001 'SAVE;'
```

With that same server still running, read the table through HTTP:

```sh
curl --noproxy '*' --data-binary 'SELECT * FROM users;' http://127.0.0.1:42002/query
```

`POST /query` accepts one UTF-8 statement as plain text, with the same engine and state as TCP. A successful select includes a header, rows and count on separate lines. A query error rejects that statement, not the session. This demonstration has no authentication; run only on a trusted machine. Stop the server with Ctrl+C.

## Protocol and limits

TCP frames start with an unsigned four-byte big-endian length counting only the body. Requests contain `id\nstatement` (up to 4,096 bytes); responses contain `id\nstatus\ntext` (up to 65,536 bytes). IDs are positive decimal int32 values with no leading zero. Only the first two response line breaks are structural. No embedded NUL, invalid UTF-8, oversize or truncated frame reaches the parser. A malformed envelope closes the connection. `QUIT;` ends just the requesting session.

Each transport reserves eight handlers before pulling. A handler has at most one outstanding response. An eight-item, 64 KiB queue feeds a single owner. The owner serializes snapshot I/O with mutations and transfers replies through individual one-shot channels. It never waits for a client to read a socket. Admission times out after 250 ms, the owner reply after ten seconds, and each socket frame read or write after five seconds. A deadline initiates cancellation; it does not bound cleanup time.

Both transports allow 65,500 bytes of result text, leaving space for the TCP envelope. The engine charges UTF-8 bytes, escapes, headings, separators, and the row count as it selects rows. Oversized results return `413` instead of partial rows. Use `LIMIT` or select fewer columns. A rejected statement remains `400` even when its diagnostic needs shortening. The REPL does not apply the network response limit.

A commit is in memory until `SAVE;` succeeds. A lost acknowledgement, mismatched ID or timeout after admission means **outcome unknown**. The client never retries automatically: a second insert could create a duplicate. Request IDs correlate replies, not deduplicate writes. A complete request already queued behind a `SAVE;` still executes if the client disconnects before the save finishes. It does not appear in that earlier snapshot.

On Ctrl+C, the service seals admission and drains accepted work. New submissions receive `503` if the connection can still carry a reply. After one second the service requests cancellation of remaining handlers, reporting stalled cleanup every 500 ms. The database owner stays alive to finish queued work; the grace period is not a hard process exit deadline.

## Verification

Run the offline suites from the repository root:

```sh
opal test --root test-projects/small-database-mutations
opal test --root test-projects/small-database-extended
opal test --root test-projects/small-database-extended/workload
```

The first project checks state directly without adding a query endpoint. The extended suite covers the engine, snapshot codec, state publication, framing, scripted transports, overload and restart. The separate workloads exercise 1,000 and 10,000 rows. None needs an external service.

`host/` keeps real loopback and PTY checks out of default discovery. On Linux, run `scripts/async_tcp_accept.sh` from the repository root after building the compiler. It runs production clients against private ephemeral listeners, audits ownership and runs six REPL cases in disposable workspaces. The gate forces short reads of the largest accepted result and checks both protocols again one byte over budget.

For the disconnect checks, the gate pauses a real `SAVE;` before replacement. It confirms the next insert is queued, closes that client, then releases the save. A query sees one inserted row and `LOAD;` restores the earlier revision without it. A separate test interrupts the acknowledgement after publication and checks that the client makes no second attempt.
