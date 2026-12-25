# Small database: mutations over loopback

From this directory, use a structured-async build of Opalescent:

```sh
opal test
opal build
./target/program
```

The server prints its bound address, for example `127.0.0.1:42137`. The OS chooses the port while binding. No external service, snapshot file or database installation is needed. Stop with Ctrl+C. State belongs to one in-memory owner and disappears on exit.

Each connection carries **one** request. Send a four-byte unsigned big-endian byte count (1–4096), then exactly that many UTF-8 bytes containing a single semicolon-terminated statement. No embedded NUL. The frame has a five-second read budget. The server sends one ASCII line, then closes. A connection that ends before any header byte needs no reply. A timeout or transport failure retires that peer.

| Example on successive connections | Reply |
| --- | --- |
| `CREATE TABLE users (id INT, name TEXT);` | `OK CREATE` |
| `INSERT INTO users VALUES (1, 'Zoë');` | `OK INSERT` |
| `UPDATE users SET name = 'Ada' WHERE id = 1;` | `OK UPDATE` |
| `DELETE FROM users WHERE id = 1;` | `OK DELETE` |

`ERR SIZE`, `ERR TRUNCATED`, `ERR TEXT`, `ERR MEMORY` and `ERR QUERY` indicate rejection without a state change. `ERR TEXT` means invalid UTF-8 or an embedded NUL; `ERR MEMORY` means the decoder could not allocate the query string. Duplicate tables, malformed queries, invalid mutations and unsupported commands (including `SELECT`, `SAVE` and `QUIT`) are query errors. An acknowledgement means the mutation was accepted in memory, not that a row necessarily matched. A lost reply leaves the outcome unknown: **do not automatically retry**.

The lexer, parser, schema, predicates, values and mutation engine are copied from `../small-database`. There is no REPL or persistence layer here. The server handles one peer at a time. This is a local demonstration, not an authenticated service.

`opal test` runs offline, including scripted short reads, state checks and separate structured-lifetime cases for response work. The repository’s separate `scripts/async_tcp_accept.sh` integration gate starts an instrumented server on private loopback. It verifies partial acknowledgements, frame expiry and shutdown during a pending read without adding a row-read endpoint or any test switches to the application.
