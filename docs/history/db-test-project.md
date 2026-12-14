# Opalescent Database and Query Language — Implementation Specification

## 1. Objective

Implement a small, functional relational database engine and SQL-inspired query language entirely in Opalescent.

This project has two equally important objectives:

1. Produce a functional, persistent database with a usable interactive command-line interface.
2. Evaluate Opalescent as a programming language and its native testing framework through the disciplined development of a substantial, nontrivial application.

The project should serve as a permanent demonstration of Opalescent's capabilities and as a regression target for future language, compiler, runtime, and standard-library development.

Development must follow strict test-driven development (TDD), using the red-green-refactor methodology, Opalescent's native testing framework, and atomic Git commits.

**This is an application development and language evaluation project, not a language development project.**

The implementation must use Opalescent as it currently exists. Any deficiencies discovered during development must be documented and, where they become blockers, explicitly brought to the project owner's attention.

Do not independently modify Opalescent to accommodate the database.

## 2. Project location and preliminary investigation

### 2.1 Mandatory project location

The project must be implemented in the repository's existing `test-projects/` directory, alongside the other Opalescent test projects.

Use:

`test-projects/small-database/`

Follow the organizational conventions established by the other test projects, particularly the simple terminal editor.

Do not create a separate repository or place the application outside `test-projects/`.

### 2.2 Repository investigation

Before writing implementation code, thoroughly investigate the current state of the Opalescent repository.

At a minimum, review:

- The current language specification and README.
- `STDLIB.md`.
- `docs/native-testing.md`, or its current location if it has moved.
- Supplementary native testing documentation, particularly assertion values, fixtures, doubles, and terminal testing.
- The existing simple terminal editor implementation and its native test suite.
- The Game of Life implementation and other substantial test projects.
- Existing compiler and standard-library tests relevant to arrays, strings, records, variants, ownership, filesystem operations, and error propagation.
- Actual standard-library registration, lowering, and runtime implementations where documentation is ambiguous.

Do not assume that a feature is available merely because a proposal, implementation file, or internal runtime function exists.

Verify that each feature you intend to use is accessible to Opalescent programs and sufficiently implemented for the intended use.

Record the starting repository revision in the project's documentation.

Follow the repository's established naming, formatting, architectural, and testing conventions.

## 3. Strict restrictions on modifying Opalescent

### 3.1 Treat Opalescent as a fixed dependency

You are authorized to implement the database application using the currently implemented capabilities of Opalescent.

You are not authorized to independently modify:

- The language syntax.
- The language specification.
- The parser or lexer of Opalescent itself.
- The type system.
- Ownership or reference semantics.
- Compiler behavior.
- Intermediate representations.
- Code generation.
- Runtime behavior.
- Memory management.
- Standard-library implementations.
- Standard-library public interfaces.
- Native testing-framework behavior.
- Native testing-framework syntax.
- Native assertion semantics.
- Repository-wide testing infrastructure.
- Compiler or runtime build configuration.
- Existing compiler or runtime tests for the purpose of accommodating the database.

This restriction applies to all such changes, regardless of their apparent size or complexity.

**Even a one-line compiler bug fix, a missing standard-library helper, or a small testing-framework improvement requires explicit approval before implementation.**

Discovering a deficiency does not grant authorization to correct it.

The fact that a proposed change appears obviously beneficial does not grant authorization to make it.

Do not interpret silence, the general project objective, or authorization to implement the database as approval to modify Opalescent itself.

### 3.2 Authorized modifications

Without additional approval, you may create and modify:

- Files belonging to `test-projects/small-database/`.
- The required root-level `docs/history/database-implementation-observations.md` file.

You may use existing repository tooling, compiler commands, runtime functionality, and testing infrastructure.

If integrating the project into a repository-wide manifest, CI workflow, test registry, or other shared infrastructure requires changes outside the authorized paths, explain the necessary changes and obtain explicit approval before making them.

Do not modify unrelated projects.

Do not revert or overwrite unrelated existing repository changes.

### 3.3 No disguised language changes

Do not circumvent these restrictions by:

- Adding private runtime functions specifically for the database.
- Exposing previously inaccessible runtime functions without approval.
- Implementing missing functionality in Rust, C, Python, or another language.
- Adding external language bindings to bypass current limitations.
- Modifying compiler behavior conditionally for this project.
- Creating application-specific compiler flags.
- Disabling compiler checks.
- Weakening ownership or type-system guarantees.
- Altering testing-framework behavior to make tests pass.
- Introducing unsafe or undocumented implementation techniques.
- Adding dependencies that perform substantive database functionality.

The project must provide an accurate evaluation of what can be accomplished using Opalescent as it currently exists.

## 4. Mandatory blocker escalation policy

### 4.1 Distinguish friction from blockers

Not every difficulty encountered during development requires stopping the project.

Classify issues into the following categories.

**Non-blocking friction**

A feature can be implemented correctly using current, supported Opalescent capabilities, but the implementation is more difficult, verbose, or inefficient than expected.

Examples:

- Additional boilerplate is required.
- A data structure is inconvenient to manipulate.
- Assertions require checking several fields individually.
- An existing API is difficult to discover.
- A supported alternative approach is less ergonomic than expected.

Document the issue in the observations file and continue if the alternative is correct, reasonably maintainable, and satisfies the specification.

**Blocking limitation**

A required behavior cannot be implemented correctly, reasonably, or meaningfully tested using the currently available language and testing capabilities.

Examples:

- A compiler defect prevents a required data structure from functioning correctly.
- The runtime corrupts or incorrectly releases a value.
- A required filesystem operation is unavailable.
- The native testing framework cannot exercise a critical behavior.
- A required operation depends on an unavailable standard-library capability.
- Implementing a requirement would necessitate an unreasonable workaround that materially compromises correctness, maintainability, or performance.

A blocking limitation requires immediate escalation.

### 4.2 Required investigation

When encountering a suspected blocker:

1. Review the relevant language and standard-library documentation.
2. Inspect existing examples and tests.
3. Inspect the relevant compiler or runtime implementation if necessary.
4. Determine whether an existing supported feature already solves the problem.
5. Reduce the problem to a minimal reproducible example.
6. Execute the reproduction and capture the actual result where possible.
7. Determine whether the issue is a confirmed defect, missing capability, intentional restriction, documentation problem, or unresolved question.
8. Investigate reasonable application-level alternatives.

Do not spend excessive time constructing increasingly complicated workarounds to avoid acknowledging a genuine limitation.

Minimal reproductions may be created within the database project's authorized directory or documented in the observations file.

Do not modify existing compiler tests or infrastructure without approval.

### 4.3 Immediate notification

Once a limitation is confirmed to be blocking, stop implementation at that blocker and notify the project owner immediately.

Do not wait until the end of the milestone.

Do not wait until the final implementation report.

Do not silently remove the affected requirement.

Do not independently decide to change the language.

Do not continue implementing dependent functionality using assumptions about how the limitation will eventually be resolved.

The project owner must be informed while the issue is still relevant to the implementation decisions.

### 4.4 Required blocker report

Every escalated blocker must include:

**Blocker title**

A concise description of the issue.

**Affected requirement**

Identify the database functionality or test that cannot be completed.

**Classification**

Identify whether the issue appears to be:

- A compiler defect.
- A runtime defect.
- A missing language capability.
- A missing standard-library capability.
- A native testing-framework limitation.
- An intentional language restriction.
- An unresolved implementation or documentation question.

**Expected behavior**

Explain what behavior the implementation requires.

**Actual behavior**

Explain what currently happens, including relevant errors or diagnostics.

**Evidence**

Provide:

- A minimal reproducible Opalescent example where possible.
- Relevant test output.
- Relevant documentation or source-code locations.
- The repository revision on which the behavior was observed.

**Impact**

Explain:

- Why the issue blocks progress.
- Which requirements are affected.
- Whether the problem compromises correctness, testing, maintainability, or performance.
- Whether other parts of the project depend on its resolution.

**Possible resolutions**

Present reasonable options, including where applicable:

1. An application-level alternative using existing Opalescent features.
2. A narrowly scoped compiler, runtime, or standard-library fix.
3. A new language or standard-library capability.
4. An improvement to the native testing framework.
5. A proposed adjustment to the database specification.
6. Deferring the affected functionality.

For each reasonable option, explain:

- What would need to change.
- The approximate implementation complexity.
- The risks and tradeoffs.
- Whether it introduces broader architectural consequences.
- Whether it would preserve the original database requirements.

**Recommendation**

Recommend a specific course of action and explain why.

**Approval required**

Clearly identify which decision is required from the project owner before proceeding.

### 4.5 Example blocker report

The following is illustrative and does not assert that this particular defect exists.

---

**BLOCKER COMPILER-001: Composite value ownership during row updates**

**Affected requirement:** Updating a database row while preserving previously returned query results.

**Classification:** Suspected compiler or runtime ownership defect.

**Expected behavior:** Modifying a stored row must not unexpectedly modify an independently owned query result.

**Actual behavior:** Under a specific sequence of nested array operations, the previously returned value changes unexpectedly.

**Evidence:** A minimal reproduction and the corresponding failing native test are attached.

**Impact:** Correct database updates cannot be guaranteed. Continuing would compromise the database's state-integrity requirements.

**Possible resolutions:**

- Restructure the database representation to avoid the affected ownership pattern. This may increase complexity and memory consumption.
- Investigate and correct the ownership behavior in Opalescent. This would require compiler or runtime changes and dedicated regression tests.
- Temporarily restrict the database's mutation functionality. This would reduce the agreed project scope.

**Recommendation:** Investigate the ownership behavior and consider a narrowly scoped language implementation fix rather than constructing a fragile application-level workaround.

**Approval required:** No compiler or runtime changes have been made. Please choose how this issue should be resolved before implementation proceeds.

---

### 4.6 Approval and resumption

Only explicit approval from the project owner authorizes a proposed language, compiler, runtime, standard-library, or testing-framework change.

Approval must apply to a specific proposed change.

Approval of one change does not authorize additional related or unrelated changes.

If a proposed fix reveals another issue requiring changes beyond its approved scope, escalate that issue separately.

If a change is approved:

- Implement only the approved scope.
- Use the appropriate repository testing infrastructure.
- Follow red-green-refactor TDD.
- Add a dedicated regression test.
- Commit the change separately from database functionality.
- Record the approval, implementation, and result in the observations file.

If the project owner chooses an application-level alternative or scope adjustment, record that decision and proceed accordingly.

When blocked, independently completable work may be identified in the blocker report, but do not silently shift to other work instead of notifying the project owner.

## 5. Development methodology

### 5.1 Implement the application in Opalescent

All substantive application functionality must be written in Opalescent.

This includes:

- Tokenization.
- Parsing.
- Query representation.
- Schema validation.
- Query execution.
- Database state management.
- Serialization and deserialization.
- Command-line interaction.
- Application tests.

Do not implement the database engine in another language and expose it through Opalescent bindings.

Do not delegate query execution to SQLite, PostgreSQL, DuckDB, or another database engine.

The purpose of the project is to exercise Opalescent itself.

### 5.2 Strict red-green-refactor TDD

All functionality must be implemented using Opalescent's native testing framework.

For every meaningful increment of functionality:

1. **Red:** Write a test describing the intended behavior before implementing that behavior.
2. Execute the test and verify that it fails for the expected reason.
3. **Green:** Implement the minimum correct functionality necessary to make the test pass.
4. Execute the relevant tests and verify that they pass.
5. **Refactor:** Improve the implementation while preserving behavior.
6. Execute the appropriate regression tests.
7. Create an atomic Git commit containing the completed increment.

Do not implement entire subsystems and subsequently write tests for them.

Do not treat manually executing the application as a substitute for automated tests.

Do not weaken assertions, remove legitimate tests, or change expected results merely to accommodate an incorrect implementation.

Where the native framework cannot express a particular assertion directly, use supported assertions against meaningful observable behavior.

If a limitation of the testing framework prevents meaningful verification of a required behavior, follow the blocker escalation policy.

Do not independently extend the testing framework.

### 5.3 Atomic Git commits

Development must proceed through small, focused, atomic commits.

Each commit must:

- Represent one coherent behavioral change, refactor, or infrastructure improvement.
- Include the tests necessary to demonstrate the change.
- Leave the relevant test suite passing.
- Have a clear, descriptive commit message.
- Avoid unrelated formatting changes, speculative refactors, and miscellaneous cleanup.

The red phase must be performed and verified locally.

Do not leave deliberately failing intermediate commits in the project history.

Examples of appropriate commits:

- `test(database): establish native testing infrastructure`
- `docs(database): establish implementation observations`
- `feat(database): tokenize integer literals`
- `feat(database): tokenize escaped string literals`
- `feat(database): parse CREATE TABLE statements`
- `feat(database): reject duplicate column names`
- `feat(database): execute INSERT statements`
- `feat(database): support equality predicates`
- `fix(database): preserve state when validation fails`
- `feat(database): encode versioned database snapshots`
- `feat(database): preserve saved data on write failure`
- `test(database): verify persistence across REPL sessions`
- `refactor(database): separate schema resolution from execution`

These are illustrative examples, not a prescribed commit count.

Avoid large commits such as `implement database`, `add parser`, or `finish milestone`.

Do not squash the entire implementation into a single commit.

Any explicitly approved changes to Opalescent itself must be committed separately from database functionality.

## 6. Mandatory project observations document

Create the following Markdown file at the root of the Opalescent repository:

`docs/history/database-implementation-observations.md`

This file must be created near the beginning of the project and maintained throughout development.

It must not be placed inside `test-projects/small-database/`.

The observations document is a primary deliverable of this project, not an optional retrospective.

### 6.1 Areas to evaluate

Document observations about:

- Difficulty using Opalescent.
- Difficulty using the native testing framework.
- Language ergonomics.
- Compiler diagnostics.
- Standard-library discoverability.
- Missing or insufficient standard-library functionality.
- Ownership and reference-management difficulties.
- Difficulties manipulating composite data structures.
- Error handling and error propagation.
- Unexpected performance characteristics.
- Compiler or runtime defects.
- Testing limitations.
- Excessive boilerplate.
- Documentation inaccuracies or omissions.
- Features that worked particularly well.
- Features that made the implementation simpler than expected.

Actively evaluate the developer experience throughout development.

Do not wait until the end of the project to reconstruct observations from memory.

### 6.2 Observation format

For each substantive observation, record:

- A unique identifier.
- A descriptive title.
- The relevant language or testing feature.
- Classification.
- Severity.
- Expected behavior.
- Actual behavior.
- A minimal reproducible example where practical.
- Relevant documentation or implementation locations.
- Impact on the database implementation.
- Any application-level alternative used.
- Whether the alternative compromises correctness, readability, maintainability, or performance.
- Suggested improvements.
- Current resolution status.

Distinguish between:

- Confirmed defects.
- Missing capabilities.
- Ergonomic problems.
- Documentation problems.
- Performance observations.
- Testing-framework limitations.
- Positive observations.
- Personal preferences or proposed improvements.

Do not misclassify unfamiliarity with an existing feature as a language defect without investigating it.

### 6.3 Blocker tracking

For every escalated blocker, additionally record:

- When it was discovered.
- Which project requirement it affects.
- The reproduction and supporting evidence.
- The available resolution options.
- The recommended resolution.
- Whether the project owner has been notified.
- The project owner's decision, if provided.
- Whether a change to Opalescent was explicitly authorized.
- The final resolution.
- Any associated commits.

Suggested statuses:

- Observed.
- Under investigation.
- Non-blocking.
- Blocking — awaiting decision.
- Approved for resolution.
- Resolved using existing capabilities.
- Resolved through approved language changes.
- Deferred by project owner.

**Recording a blocker in this file does not satisfy the immediate notification requirement.**

Blocking limitations must also be communicated directly to the project owner when they arise.

## 7. Project scope

The database must be:

- Single-process.
- Single-threaded.
- Synchronous.
- Relational.
- In-memory during normal operation.
- Persistent through explicit save/load operations.
- Accessible through an interactive command-line REPL.
- Independently usable through its database engine modules.

The database must support multiple named tables, each with a defined schema and zero or more rows.

This project consists exclusively of:

- **Milestone 1:** In-memory database, query language, and interactive REPL.
- **Milestone 2:** Persistent database snapshots, save/load behavior, and persistence-related testing.

Both milestones must produce functioning, independently testable software.

Do not expand the project beyond these milestones.

## 8. Architectural requirements

Separate the application into cohesive modules with clearly defined responsibilities.

A suggested logical structure is:

    test-projects/
      small-database/
        README.md
        src/
          main.op
          lexer.op
          parser.op
          query.op
          schema.op
          value.op
          database.op
          validation.op
          executor.op
          errors.op
          formatting.op
          repl.op
          persistence.op
        tests/
          lexer.test.op
          parser.test.op
          schema.test.op
          validation.test.op
          executor.test.op
          database.test.op
          formatting.test.op
          repl.test.op
          persistence.test.op

Adapt the actual filenames and internal module organization to existing Opalescent conventions.

The structure is illustrative. Do not create unnecessary abstractions, empty modules, or speculative interfaces merely to match it.

The intended processing flow is:

    Query text
        |
        v
    Tokenizer
        |
        v
    Parser
        |
        v
    Structured query
        |
        v
    Schema and type validation
        |
        v
    Query execution
        |
        v
    Database state and structured result

The REPL must be a consumer of the database engine, not the database engine itself.

In particular:

- Parsing must not require a terminal.
- Validation must not require a terminal.
- Query execution must not print directly to the terminal.
- Persistence must not require a terminal.
- Formatting query results must be separate from executing queries.
- Core database operations must be callable directly from Opalescent tests.

Use idiomatic Opalescent constructs and existing ownership, error, and type-system facilities.

Prefer explicit types and meaningful errors over magic values, loosely structured strings, and hidden global state.

Do not introduce speculative architecture for functionality outside the current milestones.

## 9. Database representation

### 9.1 Supported value types

Support exactly three initial column types:

| Database type | Meaning |
| --- | --- |
| `INT` | Signed 64-bit integer |
| `TEXT` | Opalescent-compatible UTF-8 string |
| `BOOL` | Boolean |

Use a typed value representation, preferably an appropriate Opalescent variant type.

Conceptually:

    Value
      Integer(int64)
      Text(string)
      Boolean(bool)

This is conceptual pseudocode, not prescribed Opalescent syntax.

Do not represent all database values internally as strings.

Do not implement implicit coercion between types.

For example:

- `42` is an integer.
- `'42'` is text.
- `true` is a boolean.
- `'true'` is text.

The database must preserve these distinctions during execution and persistence.

Integer literals outside the signed 64-bit range must be rejected rather than truncated, wrapped, or silently converted.

### 9.2 Tables and schemas

Each table must have:

- A unique name.
- An ordered collection of column definitions.
- An ordered collection of rows.

Each column definition must have:

- A unique name within its table.
- A declared value type.

Each row must have:

- Exactly one value per column.
- Values whose types match the corresponding column definitions.

Use arrays and existing Opalescent data structures initially.

Do not require a hash map implementation, indexing infrastructure, or custom memory allocator.

Resolve table and column names to positions where appropriate.

Avoid repeatedly resolving a column name during evaluation of every row.

### 9.3 Naming rules

Identifiers must:

- Begin with an ASCII letter or underscore.
- Contain only ASCII letters, digits, and underscores thereafter.
- Be case-insensitive.
- Not conflict with reserved query-language keywords.

Normalize identifiers consistently for lookup and duplicate detection.

Text values must remain case-sensitive and must not be normalized.

A table must contain at least one column.

Duplicate table names and duplicate column names must be rejected.

### 9.4 State integrity

The database must maintain its structural invariants after every operation.

Invalid queries must not leave:

- Partially created tables.
- Invalid rows.
- Partially updated rows.
- Accidentally deleted rows.
- Inconsistent schemas.
- Corrupted database state.

For mutations, validate the complete operation before publishing changes.

Use an appropriate combination of prevalidation and candidate-state construction, depending on Opalescent's actual ownership semantics.

Do not copy the entire database unnecessarily for every operation merely to simplify implementation.

Begin with correctness, then refactor where appropriate.

If the current ownership model prevents implementing these requirements correctly, treat that as a blocker rather than changing the ownership model.

## 10. Milestone 1 — Query language and in-memory database

### 10.1 Query language

Implement a deliberately limited SQL-inspired language.

Full SQL compatibility is not a requirement.

Supported statements must include:

    CREATE TABLE tasks (
        id INT,
        title TEXT,
        done BOOL
    );

    INSERT INTO tasks VALUES (1, 'Implement parser', false);

    SELECT * FROM tasks;

    SELECT id, title FROM tasks
        WHERE done = false
        LIMIT 10;

    UPDATE tasks
        SET done = true
        WHERE id = 1;

    DELETE FROM tasks
        WHERE id = 1;

SQL keywords must be case-insensitive.

Whitespace between tokens must be handled appropriately.

Statements must end with a semicolon.

The parser must reject unexpected trailing tokens after a complete statement.

The core parser must support statements containing whitespace and line breaks.

The initial REPL may accept one complete statement per input line.

Do not support multiple statements in one ordinary query-execution call.

### 10.2 Tokenizer

Implement a dedicated tokenizer that converts query text into meaningful tokens.

Token categories should include:

- Keywords.
- Identifiers.
- Integer literals.
- String literals.
- Boolean literals.
- Opening and closing parentheses.
- Commas.
- Semicolons.
- Asterisks.
- Comparison operators.
- End-of-input.

Tokens should retain source-location information sufficient to produce useful diagnostics.

At minimum, errors should identify a source position. Prefer line and column information where practical.

Recognize multi-character operators before their single-character prefixes.

Supported comparison operators:

    =
    !=
    <>
    <
    <=
    >
    >=

String literals must use single quotes.

Support doubled single quotes:

    'It''s working'

Support the following explicit string escape sequences:

| Escape | Meaning |
| --- | --- |
| `\\` | Literal backslash |
| `\n` | Newline |
| `\r` | Carriage return |
| `\t` | Tab |

Unknown escape sequences must produce an error.

Preserve ordinary UTF-8 text.

Reject embedded NUL characters at input boundaries where they are observable rather than depending on unsupported string-representation behavior.

If the current string or input APIs prevent detecting such input, investigate and document the limitation. Escalate it if it prevents the required validation from being implemented correctly.

Unicode code-point escape syntax is not required.

The tokenizer must distinguish a minus sign belonging to a negative integer from invalid input.

Arithmetic operators and arithmetic expressions are not part of this language.

### 10.3 Parser

Implement a structured parser, preferably using recursive descent or another straightforward, maintainable parsing approach.

Represent parsed statements and expressions using meaningful Opalescent types.

Do not implement query execution by repeatedly splitting strings on spaces or searching for keywords.

The parser must not directly modify database state.

Use the following grammar as the behavioral contract:

    statement       ::= create-table
                      | insert
                      | select
                      | update
                      | delete

    create-table    ::= CREATE TABLE identifier
                        "(" column-def ("," column-def)* ")"

    column-def      ::= identifier type

    type            ::= INT | TEXT | BOOL

    insert          ::= INSERT INTO identifier VALUES
                        "(" literal ("," literal)* ")"

    select          ::= SELECT projection FROM identifier
                        [WHERE expression]
                        [LIMIT nonnegative-integer]

    projection      ::= "*"
                      | identifier ("," identifier)*

    update          ::= UPDATE identifier SET
                        assignment ("," assignment)*
                        [WHERE expression]

    assignment      ::= identifier "=" literal

    delete          ::= DELETE FROM identifier
                        [WHERE expression]

    expression      ::= or-expression

    or-expression   ::= and-expression
                        (OR and-expression)*

    and-expression  ::= primary-expression
                        (AND primary-expression)*

    primary-expression ::= comparison
                         | "(" expression ")"

    comparison      ::= identifier comparison-operator literal

    literal         ::= integer | string | boolean

    query           ::= statement ";" EOF

`AND` must have higher precedence than `OR`.

Parentheses must override the default precedence.

For example:

    WHERE done = false OR id = 1 AND title = 'Example'

Must be interpreted as:

    WHERE done = false OR (id = 1 AND title = 'Example')

Keep parser recursion and resource consumption in mind.

Malformed or excessively nested input must not cause avoidable crashes.

If recursive AST representation is unexpectedly difficult in Opalescent, investigate and document the issue.

A clearly structured alternative representation is acceptable if it uses supported capabilities and preserves correctness and maintainability.

If no reasonable representation is possible, escalate the issue. Do not independently extend the type system.

### 10.4 CREATE TABLE

Example:

    CREATE TABLE users (
        id INT,
        name TEXT,
        active BOOL
    );

Requirements:

- Create a new empty table.
- Preserve declared column order.
- Reject duplicate table names.
- Reject duplicate column names.
- Reject unsupported data types.
- Reject empty schemas.
- Reject invalid identifiers.

A failed statement must not create a partial table.

### 10.5 INSERT

Example:

    INSERT INTO users VALUES (1, 'Alice', true);

Requirements:

- Resolve the target table.
- Validate the number of supplied values.
- Validate every supplied value against its corresponding column type.
- Append a complete row only after validation succeeds.
- Preserve insertion order.

Reject:

    INSERT INTO users VALUES (1, 'Alice');
    INSERT INTO users VALUES ('1', 'Alice', true);
    INSERT INTO missing_table VALUES (1);

Duplicate rows are permitted.

Primary-key constraints and automatically generated IDs are not part of this milestone.

### 10.6 SELECT

Examples:

    SELECT * FROM users;

    SELECT name, active FROM users;

    SELECT id, name FROM users
        WHERE active = true;

    SELECT name FROM users
        WHERE id >= 10 AND active = true
        LIMIT 5;

Requirements:

- Support wildcard projection.
- Support explicit ordered column projection.
- Preserve requested projection order.
- Support repeated projected columns, consistently preserving the requested output.
- Validate all referenced columns before executing a query.
- Evaluate optional predicates.
- Apply `LIMIT` after filtering.
- Preserve row insertion order.
- Return structured column metadata and result rows.
- Return a valid empty result when no rows match.

`LIMIT 0` must return zero rows.

Negative limits and out-of-range limits must be rejected.

Use linear scans initially.

Do not introduce indexes, query optimization infrastructure, or a separate query planner beyond straightforward resolution and validation.

### 10.7 Predicates

Support equality and inequality for all three value types.

Support ordering comparisons for integers.

The following are valid:

    WHERE id >= 10
    WHERE name = 'Alice'
    WHERE active != false

The following must produce type or operator errors:

    WHERE id = '10'
    WHERE active > false
    WHERE name >= 10
    WHERE name < 'Bob'

Text equality must be case-sensitive.

Validate all referenced columns, operand types, and operators before evaluating predicates against rows.

An invalid predicate must be rejected even when:

- The table is empty.
- `LIMIT 0` is specified.
- Another predicate branch would short-circuit.
- No rows would match.

After validation, use normal short-circuit evaluation for `AND` and `OR`.

### 10.8 UPDATE

Examples:

    UPDATE users SET active = false WHERE id = 1;

    UPDATE users
        SET name = 'Alice Smith', active = true
        WHERE id = 1;

Requirements:

- Resolve and validate all target columns.
- Validate all replacement values.
- Validate the predicate.
- Reject assigning to the same column more than once in one statement.
- Update only matching rows.
- Preserve row ordering.
- Return the number of affected rows.

If no `WHERE` clause is present, update all rows.

Count matching rows as affected rows, including rows already containing the assigned values.

The entire statement must be validated before mutations are published.

### 10.9 DELETE

Examples:

    DELETE FROM users WHERE active = false;

    DELETE FROM users;

Requirements:

- Resolve the table.
- Validate the predicate.
- Remove only matching rows.
- Preserve the relative ordering of remaining rows.
- Return the number of deleted rows.

If no `WHERE` clause is present, remove all rows without removing the table schema.

Deleting zero matching rows must be a successful operation.

### 10.10 Errors

Errors must be meaningful and distinguishable.

At minimum, represent the following categories:

- Unexpected character.
- Unexpected token.
- Unexpected end-of-input.
- Unterminated string literal.
- Invalid escape sequence.
- Invalid integer literal.
- Integer overflow.
- Invalid identifier.
- Unsupported data type.
- Duplicate table.
- Duplicate column.
- Unknown table.
- Unknown column.
- Incorrect value count.
- Type mismatch.
- Unsupported comparison operator for a given type.
- Invalid limit.
- Duplicate assignment.
- Filesystem failure.
- Invalid snapshot.
- Unsupported snapshot version.

Use Opalescent's native error facilities where appropriate.

Do not reduce every error to an undifferentiated string or generic failure.

Human-readable errors should include relevant context, such as:

    UnknownColumn: column 'email' does not exist in table 'users'.

    TypeMismatch: column 'id' expects INT but received TEXT.

    ParseError at line 1, column 19: expected FROM.

Malformed user input must not terminate the REPL or corrupt database state.

### 10.11 Query results

Return structured results from the database engine.

Conceptually:

    QueryResult
      TableCreated
      RowsInserted(count)
      RowsSelected(columns, rows)
      RowsUpdated(count)
      RowsDeleted(count)

Use a representation appropriate for the actual language.

Terminal formatting must be separate from these results.

Tests must be able to examine selected data and affected row counts without parsing human-readable terminal output.

### 10.12 Interactive REPL

Implement a usable command-line interface.

Example session:

    Opalescent Database
    Type HELP; for available commands.

    db> CREATE TABLE users (id INT, name TEXT, active BOOL);
    Table 'users' created.

    db> INSERT INTO users VALUES (1, 'Alice', true);
    1 row inserted.

    db> INSERT INTO users VALUES (2, 'Bob', false);
    1 row inserted.

    db> SELECT * FROM users;

    id | name  | active
    ---+-------+-------
    1  | Alice | true
    2  | Bob   | false

    2 rows returned.

    db> UPDATE users SET active = true WHERE id = 2;
    1 row updated.

    db> SELECT name FROM users WHERE active = true;

    name
    -----
    Alice
    Bob

    2 rows returned.

    db> QUIT;
    Goodbye.

The REPL must support:

- All implemented query statements.
- `HELP;`
- `SHOW TABLES;`
- `DESCRIBE table_name;`
- `QUIT;`

The introspection commands must display real database state.

`SHOW TABLES` should list tables in creation order.

`DESCRIBE` should display column names and declared types in schema order.

Treat these as introspection or application commands, distinct from ordinary mutation statements where appropriate.

Handle blank input, invalid input, and EOF gracefully.

Use a simple, readable, deterministic result format.

Escape text containing tabs, newlines, carriage returns, backslashes, or output delimiters so that a single value does not corrupt the display structure.

Complex terminal rendering, command history, autocomplete, and rich terminal interaction are not required.

## 11. Milestone 1 testing requirements

Use Opalescent's native testing framework for all substantive application tests.

The following coverage areas are minimum requirements, not an exhaustive list.

### 11.1 Tokenizer tests

Cover:

- Individual token types.
- Mixed-case keywords.
- Identifier boundaries.
- Whitespace and multiline input.
- Positive, zero, and negative integers.
- Signed 64-bit integer boundaries.
- Out-of-range integer literals.
- Empty strings.
- Escaped quotes.
- Escaped backslashes.
- Escaped control characters.
- UTF-8 text.
- Unterminated strings.
- Invalid characters.
- Unknown escape sequences.
- Multi-character comparison operators.
- Source positions.

### 11.2 Parser tests

Cover:

- Every supported statement.
- Wildcard and explicit projections.
- Multiple column definitions.
- Multiple assignments.
- Optional predicates.
- Optional limits.
- Comparison expressions.
- Boolean precedence.
- Nested parentheses.
- Missing delimiters.
- Unexpected tokens.
- Missing semicolons.
- Unexpected trailing input.
- Unsupported statements.

Verify parsed structures using supported typed assertions, tags, fields, and accessors.

Do not assume that the testing framework supports whole-value equality for arbitrary recursive or payload-bearing structures.

If meaningful assertions are genuinely impossible with the current framework, escalate the issue rather than modifying the framework.

### 11.3 Schema and execution tests

Cover:

- Multiple independent tables.
- Empty tables.
- Duplicate table names.
- Duplicate column names.
- Missing tables and columns.
- Type mismatches.
- Incorrect value counts.
- Successful inserts.
- Insertion ordering.
- Projection ordering.
- Repeated projected columns.
- Every supported comparison.
- Every invalid comparison category.
- Nested predicates.
- Empty result sets.
- Limits below and beyond the number of matching rows.
- `LIMIT 0`.
- Updating one, multiple, all, and zero rows.
- Deleting one, multiple, all, and zero rows.
- Isolation between unrelated tables.

### 11.4 State-integrity tests

Explicitly verify that failed mutations do not modify existing database state.

For example:

1. Create a table.
2. Insert several valid rows.
3. Attempt an invalid update.
4. Select the existing rows.
5. Verify that all original values remain unchanged.

Repeat this pattern for:

- Failed table creation.
- Failed insertion.
- Failed update.
- Failed deletion.
- Invalid predicates.
- Invalid secondary assignments in an otherwise valid update.

Include tests that exercise the ownership and lifetime of composite values across repeated database operations.

Verify that modifying one database row does not unintentionally alter unrelated rows or previously returned owned query results.

Include deterministic sequences of operations that repeatedly insert, update, select, and delete data.

If these tests reveal a defect in Opalescent itself, document and escalate it according to the blocker policy.

### 11.5 REPL tests

Use the existing native terminal-testing capabilities where supported.

Exercise:

- Starting the application.
- Creating a table.
- Inserting data.
- Selecting data.
- Displaying invalid-query errors.
- Continuing after an error.
- Inspecting tables and schemas.
- Exiting successfully.

Respect the actual native terminal driver's supported launch arguments and platform limitations.

Do not create an external test harness merely to avoid using Opalescent's native testing framework.

If the current terminal driver cannot support a required integration test, investigate and escalate the limitation when it blocks meaningful verification.

### 11.6 Native framework utilization

Make meaningful use of supported features, including:

- Named examples for related behavioral cases.
- Typed assertions.
- Worlds and isolated fixtures.
- Explicit setup and cleanup.
- Typed doubles where dependency substitution is appropriate.
- Terminal testing for real interactive behavior.
- Diagnostic attachments where useful.

Do not invent unsupported assertion syntax or testing-framework functionality.

Document meaningful friction encountered while using these features.

## 12. Milestone 1 completion gate

Milestone 1 is complete only when:

- The application builds successfully.
- All supported query statements work.
- Multiple tables can be created and manipulated independently.
- Invalid statements produce useful errors.
- Failed mutations preserve database state.
- The query engine is independently testable.
- The REPL is functional.
- Native application tests pass.
- Relevant existing repository regression tests pass.
- The supported query grammar is documented.
- Atomic commits accurately reflect incremental development.
- The observations document has been maintained.
- No unauthorized changes to Opalescent have been made.
- All blocking issues have been resolved through existing capabilities or explicit project-owner decisions.

Do not begin Milestone 2 until Milestone 1 reaches a stable, tested state.

Do not declare a milestone complete by silently omitting requirements that cannot currently be implemented.

## 13. Milestone 2 — Database persistence

Add persistence through explicit, versioned database snapshots.

The database must remain an in-memory database during execution.

Persistence must be an independent module rather than functionality embedded throughout the query executor.

### 13.1 Persistence commands

Add:

    SAVE;
    LOAD;

The application must accept a database filename as a positional command-line argument.

Use that filename as the database's persistence destination.

Example conceptual invocation:

    small-database my-database.odb

Use the repository's actual build and execution conventions to make this invocation available.

At startup:

- If the specified file exists, load and validate it.
- If the specified file does not exist, initialize an empty database.
- If the file exists but cannot be read or decoded, report the error and exit unsuccessfully.
- Never silently replace a corrupt or unreadable database with an empty database.

A missing file must be distinguished from other filesystem failures.

Do not create the destination file until a successful save is requested.

Support a filename-free, in-memory mode if practical, with persistence commands returning a clear error when no filename is configured.

Keep the one-filename invocation compatible with the existing native terminal test driver where possible.

If the existing command-line or filesystem APIs cannot provide the required behavior, escalate the limitation. Do not add missing APIs independently.

### 13.2 Snapshot format

Implement a small, explicitly versioned snapshot format.

Prefer a straightforward UTF-8 text format that can be implemented correctly using the existing standard library.

A suggested approach is:

    OPALDB 1
    CREATE TABLE users (id INT, name TEXT, active BOOL);
    INSERT INTO users VALUES (1, 'Alice', true);
    INSERT INTO users VALUES (2, 'Bob', false);
    CREATE TABLE tasks (id INT, title TEXT, done BOOL);
    INSERT INTO tasks VALUES (1, 'Implement persistence', false);
    END 2 3

The first line identifies the format and version.

Subsequent records describe schemas and rows.

The final line contains an end marker, the number of tables, and the total number of rows.

Reusing the existing tokenizer, parser, validation, and execution infrastructure for snapshot decoding is encouraged.

However, snapshot decoding must restrict the accepted statement types to schema creation and row insertion.

Do not execute arbitrary application commands when loading a snapshot.

In particular, reject:

- `SAVE` and `LOAD` commands.
- `SELECT` statements.
- `UPDATE` statements.
- `DELETE` statements.
- REPL commands.
- Invalid or unsupported snapshot records.

Use deterministic, canonical serialization.

Preserve:

- Table creation order.
- Column declaration order.
- Row insertion order.
- Original value types.
- Integer values without loss of precision.
- Boolean values.
- Empty text values.
- UTF-8 text.
- Quotes, backslashes, tabs, newlines, and carriage returns.

Use the query language's established escaping rules.

Ensure that strings containing line breaks are serialized using escape sequences rather than unintentionally introducing extra snapshot records.

Validate end-of-snapshot framing and counts when loading.

This framing is not a cryptographic checksum and must not be documented as comprehensive corruption detection.

Document the exact snapshot format in the project README or a dedicated format specification.

### 13.3 Serialization

Serialization must be independently callable and testable.

It must not modify database state.

Equivalent database states with identical ordering must produce identical serialized output.

Do not require a complete JSON library, generic serializer, or external serialization dependency.

An empty database and a database containing empty tables must both serialize successfully.

If an in-memory value cannot be represented faithfully by the snapshot format, serialization must fail explicitly rather than discard or modify the value.

If the limitation originates from Opalescent itself and prevents a required value from being represented correctly, follow the blocker escalation policy.

### 13.4 Deserialization

Deserialization must produce a fully validated candidate database.

Do not modify the currently active database while parsing or validating a snapshot.

The loading sequence must conceptually be:

1. Read the snapshot.
2. Validate its header and version.
3. Decode its contents into a candidate database.
4. Validate all schemas and rows.
5. Validate the end-of-snapshot framing.
6. Replace the active database only after every preceding operation succeeds.

Reject:

- Missing or invalid headers.
- Unsupported versions.
- Truncated snapshots.
- Missing end markers.
- Incorrect framing counts.
- Unexpected trailing records.
- Invalid UTF-8.
- Duplicate tables.
- Duplicate columns.
- Incorrect row widths.
- Type mismatches.
- Invalid literals.
- Malformed strings.
- Disallowed statements.

A failed `LOAD` must leave the existing database intact, including unsaved modifications.

A successful explicit `LOAD` replaces the active database, including unsaved modifications.

Document this behavior clearly in the help output and README.

### 13.5 Saving

Use Opalescent's existing atomic-write functionality where appropriate.

The save operation must:

1. Serialize the complete database.
2. Write the serialized snapshot using the appropriate existing atomic replacement API.
3. Report success only when the write operation succeeds.
4. Preserve the active in-memory database regardless of the write outcome.

Do not delete or truncate the existing destination file before successfully preparing its replacement.

A failed save before replacement must preserve the previously saved file.

If saving fails, the user must be able to:

- Continue querying the active database.
- Continue modifying the active database.
- Retry the save.

The implementation must not claim stronger durability guarantees than the underlying standard-library and runtime implementation provides.

The existing atomic-write functionality has previously been observed to perform blocking temporary-file replacement without an explicit stable-storage flush.

Verify its current implementation.

Atomic replacement must not be confused with guaranteed durability across a system crash or power failure.

Document the actual guarantees and limitations.

Guaranteed power-loss durability is not a requirement of this milestone.

Do not add filesystem synchronization primitives, change atomic-write behavior, or implement missing durability functionality without explicit approval.

The absence of power-loss durability alone is not a blocker because that guarantee is outside the agreed scope.

### 13.6 Dirty-state tracking

Track whether database state has changed since its last successful save or load.

Requirements:

- A newly initialized empty database begins clean.
- Successful table creation and insertion mark the database dirty.
- An update marks the database dirty if it actually changes at least one stored value.
- A deletion marks the database dirty if it removes at least one row.
- Failed queries must not change dirty state.
- Read-only queries must not change dirty state.
- A successful save marks the database clean.
- A failed save preserves the existing dirty state.
- A successful load marks the database clean.
- A failed load preserves the existing dirty state.

A dirty flag does not need to detect whether a later sequence of changes happens to restore the last saved state exactly.

Display a dirty-state indicator in the REPL prompt or status output.

For example:

    db> SELECT * FROM users;
    ...
    db> INSERT INTO users VALUES (3, 'Charlie', true);
    1 row inserted.
    db*> SAVE;
    Database saved.
    db>

`QUIT` and EOF must not implicitly save changes.

If a persistent database is dirty when exiting, clearly report that unsaved changes are being discarded.

## 14. Milestone 2 testing requirements

### 14.1 Serialization tests

Cover:

- Empty database.
- Single empty table.
- Multiple empty tables.
- Multiple populated tables.
- All supported value types.
- Minimum and maximum signed 64-bit integers.
- Empty strings.
- UTF-8 strings.
- Embedded quotes.
- Embedded backslashes.
- Tabs, carriage returns, and newlines.
- Deterministic output.
- Correct snapshot version and framing.

### 14.2 Deserialization tests

Cover:

- Valid empty snapshots.
- Valid populated snapshots.
- Missing headers.
- Unsupported versions.
- Missing end markers.
- Incorrect table and row counts.
- Invalid schemas.
- Invalid values.
- Invalid row widths.
- Duplicate definitions.
- Disallowed statements.
- Malformed and truncated content.
- Unexpected trailing content.
- Invalid UTF-8 and invalid input at supported input boundaries.

### 14.3 Round-trip tests

Establish the following behavioral invariant:

    deserialize(serialize(database)) is equivalent to database

Verify this across representative database states.

Equivalence must include schemas, row ordering, column ordering, value types, and values.

Do not rely on unsupported whole-object equality.

Use appropriate typed assertions, explicit accessors, structural comparison, or equivalent observable query results.

Also verify that serializing a successfully deserialized canonical snapshot reproduces the canonical snapshot contents.

### 14.4 Real filesystem tests

Use isolated native test worlds or temporary filesystem fixtures.

Cover:

- Saving to a previously nonexistent file.
- Saving over an existing valid database file.
- Loading a previously saved database.
- Starting a new database when the specified file is absent.
- Rejecting unreadable or corrupt existing files.
- Handling a missing or invalid destination directory.
- Preserving data across multiple saves.
- Preserving independently created database files.
- Cleaning up test-created files.

Do not modify unrelated files on the developer's machine.

Account for platform-specific filesystem behavior rather than assuming that every failure can be reproduced identically on every platform.

### 14.5 Injected filesystem-failure tests

Use native typed doubles at the appropriate imported filesystem boundary.

Follow the patterns established in the simple terminal editor's native tests.

Inject representative failures supported by the current native runtime and testing framework, such as:

- Filesystem full.
- Permission denied.
- Read failure.
- Write failure.
- Replacement failure where meaningfully injectable.

Verify that:

- A failed save reports an appropriate error.
- The in-memory database remains accessible.
- Unsaved modifications remain available.
- Dirty state is preserved.
- A later successful save remains possible.
- A failed load does not replace the active database.

Distinguish between testing application-level failure handling and testing actual filesystem atomicity.

A double that returns a failure without performing a write does not, by itself, demonstrate the atomic replacement implementation's behavior under real partial writes or system crashes.

Document fault-injection limitations in the observations file.

If a required failure path cannot be meaningfully verified using the existing infrastructure, escalate the testing limitation. Do not independently add new fault-injection infrastructure to Opalescent.

### 14.6 End-to-end persistence tests

Where supported by the native terminal framework, implement a test covering the complete lifecycle:

1. Start the REPL with a fresh temporary database filename.
2. Create a table.
3. Insert multiple rows.
4. Save the database.
5. Exit.
6. Start a new REPL instance using the same filename.
7. Query the previously saved table.
8. Verify that schemas and values have survived.
9. Modify the loaded data.
10. Save again.
11. Exit.
12. Reopen and verify the updated data.

Add a separate test verifying that unsaved changes are not automatically persisted.

Add a test verifying that an invalid query after loading does not corrupt the loaded state.

Respect the actual capabilities and platform restrictions of the native terminal driver.

Any limitation that prevents meaningful verification must be documented and escalated where blocking.

## 15. Suggested implementation sequence

Follow an incremental sequence of vertical, tested slices.

Each numbered area represents a development stage that should contain multiple atomic commits where appropriate.

### Milestone 1

1. Repository investigation and recording of the starting revision.
2. Project initialization inside `test-projects/small-database/`.
3. Root-level observations document.
4. Native test infrastructure and initial failing/passing test.
5. Core database value representation.
6. Tokenization of basic query elements.
7. String and integer literal handling.
8. `CREATE TABLE` parsing.
9. Schema representation and validation.
10. In-memory table creation.
11. `INSERT` parsing and execution.
12. Wildcard `SELECT` parsing and execution.
13. Basic interactive REPL.
14. Explicit column projections.
15. Comparison predicates.
16. Boolean expressions and precedence.
17. Query limits.
18. `UPDATE`.
19. `DELETE`.
20. Table and schema introspection.
21. Result formatting and diagnostics.
22. State-integrity and ownership regression tests.
23. Native terminal integration tests.
24. Milestone 1 documentation and regression validation.
25. Milestone 1 completion gate.

Build a working vertical slice as early as possible.

Do not spend the entire first half of the project constructing a comprehensive parser or speculative architecture without executing real queries.

### Milestone 2

1. Establish the snapshot format contract.
2. Implement serialization for empty databases.
3. Implement schema serialization.
4. Implement row and value serialization.
5. Implement complete snapshot framing.
6. Implement deserialization into a candidate database.
7. Add malformed-snapshot and round-trip tests.
8. Add filesystem saving.
9. Add filesystem loading.
10. Add atomic replacement usage and failure-preservation tests.
11. Add startup filename handling.
12. Add REPL persistence commands.
13. Add dirty-state tracking.
14. Add injected filesystem failure tests.
15. Add full persistence lifecycle tests.
16. Finalize documentation.
17. Complete the project observations and final evaluation.
18. Run final application and repository regression tests.
19. Verify the final acceptance criteria.

The sequence may be adapted to actual dependencies discovered during development, provided TDD, atomic commits, milestone boundaries, and the blocker escalation policy remain intact.

Do not interpret this flexibility as authorization to modify Opalescent or silently adjust required behavior.

## 16. Performance and resource considerations

Correctness is the first priority, but avoid unnecessarily inefficient designs.

Pay particular attention to:

- Repeated string indexing during tokenization.
- Repeated table and column name resolution.
- Unnecessary copying of rows and tables.
- Repeated concatenation of large strings.
- Allocation behavior when constructing query results.
- Ownership behavior when modifying nested arrays and records.
- Deeply nested predicates.
- Malformed or unusually large input.
- Full-database memory usage during snapshot creation and loading.

Use existing string builders where appropriate.

Do not introduce speculative optimization frameworks.

Establish a modest, repeatable performance workload that exercises:

- Inserting 1,000 rows.
- Inserting 10,000 rows.
- Selecting a small subset from 10,000 rows.
- Updating a large subset of rows.
- Deleting a large subset of rows.
- Saving and loading a database containing 10,000 rows.

Use direct engine calls where possible so terminal rendering does not dominate measurements.

If practical, record elapsed time and memory behavior using available repository tooling.

Do not impose arbitrary performance thresholds before establishing a baseline.

Record observed performance bottlenecks and distinguish application algorithm problems from language or runtime problems where evidence permits.

If the current language or runtime makes a particular workload impractical, document the result rather than concealing it.

Do not independently optimize the compiler, runtime, or standard library.

If a performance limitation materially prevents a required workload from functioning, escalate it with measurements, a reproduction, and recommendations.

A performance observation alone does not authorize changing Opalescent.

## 17. Documentation deliverables

### 17.1 Project README

Create:

`test-projects/small-database/README.md`

The project README must include:

- Project purpose.
- Starting Opalescent repository revision.
- Build instructions.
- Execution instructions.
- Native test execution instructions.
- Supported value types.
- Complete supported query grammar.
- String escaping rules.
- Identifier rules.
- Example queries.
- Example REPL session.
- Persistence instructions.
- Snapshot format.
- Error-handling behavior.
- Dirty-state behavior.
- Persistence guarantees and limitations.
- Architectural overview.
- Known limitations.
- Relevant developer observations or links to the root observations document.
- Any explicitly approved deviations from this specification.

Commands in the documentation must be verified against the actual repository.

Do not invent compiler flags or native testing commands.

The documentation must distinguish implemented behavior from potential future work.

### 17.2 Root-level observations document

Maintain:

`docs/history/database-implementation-observations.md`

This document must contain the ongoing developer-experience evaluation, confirmed issues, blocker reports, recommendations, and project-owner decisions described in this specification.

Do not substitute a brief project README section for this document.

## 18. Explicitly out of scope

Do not implement:

- Networking or socket communication.
- Servers or remote clients.
- Concurrent or parallel database execution.
- Language-level asynchronous execution.
- Multi-process database access.
- File locking for simultaneous database users.
- Authentication or authorization.
- Full SQL compatibility.
- JOIN operations.
- Aggregate functions.
- GROUP BY.
- ORDER BY.
- DISTINCT.
- Subqueries.
- Arithmetic expressions.
- NULL values.
- Floating-point database values.
- Primary keys or foreign keys.
- Unique constraints.
- Automatically generated IDs.
- Secondary indexes.
- B-trees.
- Query optimization.
- Prepared statements.
- Multi-statement transactions.
- Write-ahead logging.
- Crash recovery protocols.
- Guaranteed power-loss durability.
- Incremental on-disk storage.
- Database encryption.
- Compression.
- A graphical interface.
- A package manager or external dependency ecosystem.
- Independent changes to Opalescent's language, compiler, runtime, standard library, or testing framework.

Do not create placeholder implementations for these features.

Do not introduce speculative architecture primarily intended to accommodate them.

The resulting database should be well structured and maintainable, but its implementation must be driven by the requirements of the current two milestones.

## 19. Final acceptance criteria

The project is complete only when all applicable criteria below are satisfied or an explicit deviation has been approved by the project owner.

### Application

- [ ] The project is located at `test-projects/small-database/`.
- [ ] All substantive application functionality is implemented in Opalescent.
- [ ] The database supports multiple independent tables.
- [ ] All three declared value types work correctly.
- [ ] All required query statements are implemented.
- [ ] Predicate precedence and grouping are correct.
- [ ] Invalid queries produce useful errors.
- [ ] Failed mutations preserve database state.
- [ ] Query execution is independently testable without terminal interaction.
- [ ] The interactive REPL is functional.

### Persistence

- [ ] Snapshot serialization is deterministic and versioned.
- [ ] Snapshot deserialization validates input before publishing state.
- [ ] Saving and loading preserve schemas, rows, values, and ordering.
- [ ] Failed saves preserve the active database.
- [ ] Failed loads preserve the active database.
- [ ] Dirty-state tracking behaves correctly.
- [ ] Persistence limitations are accurately documented.

### Testing and development

- [ ] Native application tests pass.
- [ ] Relevant existing repository regression tests pass.
- [ ] Real terminal integration tests pass on supported platforms.
- [ ] Filesystem failure paths have meaningful automated coverage.
- [ ] Representative performance workloads have been exercised.
- [ ] Development followed red-green-refactor TDD.
- [ ] Git history consists of focused, atomic commits.

### Documentation and language evaluation

- [ ] The project README is complete and accurate.
- [ ] `docs/history/database-implementation-observations.md` exists at the repository root.
- [ ] The observations document has been maintained throughout development.
- [ ] Language and testing-framework difficulties are documented.
- [ ] Blocking limitations were communicated when discovered.
- [ ] All project-owner decisions concerning blockers are recorded.
- [ ] No unauthorized changes to Opalescent were made.
- [ ] Any authorized changes were implemented and committed separately.
- [ ] No out-of-scope subsystem has been introduced.

Unmet requirements must be reported explicitly.

Do not mark an acceptance criterion complete merely because the current language cannot support it.

Do not independently decide that a requirement is inapplicable to avoid escalating a blocker.

## 20. Final implementation report

Upon completing both milestones, provide a concise but substantive report covering the following.

### Implementation

- What was implemented.
- Where the project is located.
- How to build and run it.
- How to run its native tests.
- The actual implemented query-language capabilities.
- The actual persistence behavior.

### Verification

- Native test counts and results.
- Existing repository regression test results.
- Terminal integration test results.
- Performance measurements, where available.
- Known platform limitations.
- Any tests that could not be executed and why.
- Any acceptance criteria that remain unmet.

Do not fabricate test counts, execution results, performance measurements, or platform verification.

### Language evaluation

Summarize:

- Which Opalescent features worked especially well.
- Which features were unexpectedly difficult to use.
- The most significant compiler or runtime limitations encountered.
- Standard-library improvements suggested by the project.
- Difficulties encountered using the native testing framework.
- Defects discovered.
- Application-level alternatives used.
- Remaining workarounds.
- Recommended future improvements to Opalescent.

Reference the detailed root-level observations document.

### Blockers and approvals

Summarize:

- All blockers discovered.
- When they were escalated.
- The proposed resolution options.
- Decisions made by the project owner.
- Any requirements that were deferred or adjusted.
- Any explicitly authorized changes to Opalescent.
- The corresponding commits.
- Remaining unresolved limitations.

If no changes to Opalescent were required, state that explicitly.

### Development history

Summarize the atomic commits and milestone progression.

Explain any meaningful deviations from this specification and why they were necessary.

Verify the final repository diff against the starting revision and identify all files changed by the project.

Confirm that changes outside the authorized project directory and observations document were explicitly approved.

Preserve unrelated repository changes.

## 21. Guiding principles

This project is not merely an exercise in producing a database that appears to work.

It is an exercise in determining whether Opalescent, as it currently exists, can support the disciplined development of a substantial, maintainable, correctly tested software application.

Prioritize:

- Correctness.
- Explicit behavior.
- Meaningful tests.
- Idiomatic language usage.
- Clear module boundaries.
- Useful diagnostics.
- Accurate evaluation of the developer experience.
- Transparency about language limitations.

The limitations of Opalescent are valuable findings in their own right.

A genuine blocker is not a failure of the application development process. It is actionable evidence that informs future language development.

Do not conceal these findings behind unnecessary workarounds.

Do not independently fix them simply to complete the database.

When a required behavior cannot be implemented correctly with current Opalescent, stop, document the evidence, communicate the blocker, recommend potential resolutions, and obtain an explicit decision from the project owner.

The project owner retains authority over the evolution of Opalescent.

The database should be useful in its own right while providing trustworthy evidence for the continued development of the language.
