# Design records

These documents compare alternatives. A proposal is not a promise of support. For code you can run, use the [crash course](../../OPALESCENT_CRASH_COURSE.md) and [standard library](../../STDLIB.md).

- [Language proposals](language-proposals/) and [error declarations](error-declaration-proposals/proposal.md)
- [Error handling alternatives](error-handler-proposals/COMPARISON.md)
- [Standard library](stdlib-proposals/README.md) and [Game of Life API experiments](game-of-life-proposals/COMPARISON.md)
- [Memory management alternatives](memory-model-proposals/COMPARISON.md); the active contract is the [memory model](../../language-spec/requirements/memory-model.md).
- [Hot reload design](hot-reload.md); the current `watch` command recompiles and reruns a file.

**Build inputs:** the [module resolver](../../src/type_system/module_resolver/terminal_proposal_modules.rs) embeds the selected [terminal session](stdlib-proposals/terminal-session-input/typed-event-session/typed_event_session.types.op), [chord](stdlib-proposals/terminal-session-input/terminal_chords.types.op) and [test backend](stdlib-proposals/terminal-session-input/terminal_testing.types.op) declarations. Keep those files in sync with the implementation and run the terminal integration tests when changing them.
