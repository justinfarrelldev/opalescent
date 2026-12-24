# Weather greeting

A small animated sky in Opalescent. The current executable is an **offline preview**, not a live forecast. It reads the local clock, but does not request device location or contact a weather service. The city is an optional display label.

From this folder, with `opal` on your path:

```sh
opal run
opal test
```

Or use the compiler from this worktree:

```sh
../../target/debug/opalescent build
./target/program rain 'Orlando FL'
./target/program 'partly cloudy' Tokyo --reduced-motion
./target/program snow Helsinki --snapshot
./target/program fog London --plain
```

Choose `clear`, `partly cloudy` (default), `overcast`, `rain`, `thunder`, `snow` or `fog`. Unknown conditions give a neutral sky. Use an empty second argument if you want a flag without a locality, e.g. `./target/program clear '' --snapshot`.

In an interactive ANSI terminal the little cloud bobs for about half a second, then the scene opens around it. Try resizing during the reveal: the cloud should stay centered and keep moving without a restart. The previous screen returns at the end. Reduced motion shows two stills and redraws them on resize. Viewports over 320 columns, 160 rows or 20,000 cells fall back to plain text to bound the work per frame. Redirected output and `--plain` give a one-line greeting; `--snapshot` prints a full 54 by 15 grid without cursor controls.

`src/animation.op` starts the clock and forecast **after** the first write. Both send to one capacity-one mailbox. Only the renderer writes frames, and it joins the producers on exit. `src/main.op` supplies the local preview condition. `src/lookup.op` and `src/forecast.op` exercise the separate bounded request and consent pipeline with scripted transports in tests.

The regular test suite uses virtual time, injected frame sinks and offline responses. After building, `python3 preview_check.py` additionally checks real output on a private POSIX pseudo-terminal, including a resize, screen restoration and plain output. It needs no network or physical terminal.
