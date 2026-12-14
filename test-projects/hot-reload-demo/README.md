# Greeting module

Run `opal run` in this directory. The entry point in [main.op](src/main.op) imports `greet` from [greeting.op](src/greeting.op) and prints `Hello from hot-reload-demo`.

This is an input for hot-reload experiments, not a live reload host. Edit the greeting and run the command again to see the change. See the [hot-reload tests](../../tests/hot_reload_integration.rs) for the host behavior.
