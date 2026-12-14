# Modules

Put imports before declarations. Use `public` to export a name and keep internal helpers private. `entry main` selects the application entry point. Use `opal check --project path` to check reachable modules together.

| Source file | Contents | Import example |
| --- | --- | --- |
| `patterns.op` | Values and functions | `import create_seed_board from ./patterns` |
| `models.types.op` | Types, error sets and type imports | `import type User as Account from ./models.types` |

Relative imports omit the final `.op`, not the `.types` part. Use `as` to avoid collisions. See [aliased types](../../test-projects/import-types-aliased/src/main.op) and [multiple type imports](../../test-projects/import-types-multiple/src/main.op).

Built-in modules use bare names, for example `import random_int32 from math`, `import path_from, read_text_sync from standard` and `import type FilesystemTextReadErrors from standard.errors`. See the [standard library](../../STDLIB.md). Package manager commands are not yet implemented; don't rely on package installation for local imports.
