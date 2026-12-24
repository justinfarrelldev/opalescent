# Weather greeting

A small animated sky in Opalescent. By default this is an **offline preview**. It reads the local clock, but does not request device location or contact a weather service. In preview mode the city is an optional display label.

From this folder, with `opal` on your path:

```sh
opal run > greeting.txt  # plain preview
opal test
```

For interactive use, build and launch the executable directly so your shell waits for screen restoration on Ctrl+C. Use `opal build` or the compiler from this worktree:

```sh
../../target/debug/opalescent build
./target/program rain 'Orlando FL'
./target/program 'partly cloudy' Tokyo --reduced-motion
./target/program snow Helsinki --snapshot
./target/program fog London --plain
```

### Opt in to live weather

```sh
./target/program --live 'Orlando,FL'
./target/program --live 'Tokyo' --plain
```

`--live` sends the supplied city and optional region to **wttr.in** over HTTPS. Do not enter an address or coordinates. Missing or invalid localities skip the request; no IP lookup is used. This executable currently requires an explicit city for live results. Build with libcurl development headers and run with libcurl 7.84+ (thread-safe initialization, asynchronous DNS, HTTPS), system trust roots and network access. The lookup has a five-second deadline; cancellation waits for transport cleanup. Only a successful response of at most 256 bytes with a recognized condition selects a weather scene. Missing support, errors and unknown conditions give a neutral greeting.

### Preview and display

Choose `clear`, `partly cloudy` (default), `overcast`, `rain`, `thunder`, `snow` or `fog`. Unknown conditions give a neutral sky. Use an empty second argument if you want a flag without a locality, e.g. `./target/program clear '' --snapshot`.

In an interactive ANSI terminal the little cloud bobs for about half a second, then the scene opens around it. Try resizing during the reveal: the cloud should stay centered and keep moving without a restart. The previous screen returns at the end. Reduced motion shows two stills and redraws them on resize. Viewports under four rows or over 320 columns, 160 rows or 20,000 cells fall back to plain text to bound the work per frame. Redirected output and `--plain` give a one-line greeting; `--snapshot` prints a full 54 by 15 grid without cursor controls.

`src/animation.op` starts the clock and forecast **after** the first write. Both send to one capacity-one mailbox. Only the renderer writes frames, and it joins the producers on exit. `src/live.op` selects the preview or passes a request adapter to `src/lookup.op`. Tests exercise the same request boundary and the consent pipeline with scripted transports.

The regular test suite uses virtual time, injected frame sinks and offline responses. After building, `python3 preview_check.py` additionally checks real output on a private POSIX pseudo-terminal, including a resize, screen restoration and plain output. It needs no network or physical terminal.
