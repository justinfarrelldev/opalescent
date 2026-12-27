# Weather greeting

Live weather is the default. `./target/program` and `./target/program --live` both ask for the device city when no permission has been saved. On a supported device, a dialog asks whether to use your location and share the nearest city with **wttr.in**. Declining, ignoring the dialog, or having no usable location gives a neutral greeting without a weather request. The app never uses an IP lookup. To stay offline, name a sky such as `rain`.

From this folder, with `opal` on your path:

```sh
opal run                 # automatic location with permission
opal test
```

For interactive use, build and launch the executable directly so your shell waits for screen restoration on Ctrl+C. Use `opal build` or the compiler from this worktree:

```sh
../../target/debug/opalescent build
./target/program
./target/program rain 'Orlando FL'
./target/program 'partly cloudy' Tokyo --reduced-motion
./target/program snow Helsinki --snapshot
./target/program fog London --plain
```

### Running at startup

Run the built executable **without flags** from your terminal startup command. On the first launch select **Always allow** to use a fresh device fix on future launches without another dialog. **Allow once** applies to one launch only. **Deny**, closing the dialog and expiry do not authorize location access. If you prefer a fixed place or don't have a GPS receiver, use `./target/program --live 'Orlando,FL'` instead. Neither route requires recompiling at login.

A saved permission is specific to the executable's path, contents and recipient. Moving the program or changing its binary can prompt again. The private permission file contains no city, coordinates or forecast. If permission cannot be saved, the dialog warns you that approval applies only to this launch. To revoke saved wttr.in permissions for subsequent launches, run this command from the project directory:

```sh
/usr/bin/python3 -I -S ../../scripts/weather_forget_location.py
```

### Automatic location

The Linux build needs `/usr/bin/python3` and the unzipped [GeoNames cities15000.txt](https://download.geonames.org/export/dump/cities15000.zip) at `~/.local/share/opalescent/cities15000.txt` or `/usr/share/geonames/cities15000.txt` (GeoNames, CC BY 4.0). No data is downloaded by the app. The Linux provider requires Zenity on a graphical desktop and a local GPS receiver served by gpsd on loopback. Under WSL the same Linux prerequisites apply. Windows Location Services via PowerShell are not used: the Linux process cannot reliably stop and join a Windows dialog.

The dialog and lookup share a 15-second deadline. The helper matches the device fix locally to a city within 30 km; coordinates are never sent to the weather service. Other hosts, missing prerequisites and unsupported fixes fall back to a greeting. `--plain` and `--reduced-motion` alone still use automatic location.

### Override the city

```sh
./target/program --live 'Orlando,FL'
./target/program --live 'Tokyo' --plain
```

`--live` sends the supplied city and optional region to **wttr.in** over HTTPS. Do not enter an address or coordinates. A supplied city bypasses device lookup. An invalid override skips the request; no IP lookup is used. Omit the city entirely to use automatic location. Build with libcurl 7.84+ development headers and run with libcurl 7.84+ (thread-safe initialization, asynchronous DNS, HTTPS), system trust roots and network access. For named hosts, use libcurl with c-ares or a standalone Linux build with `/usr/bin/getent`. The latter uses up to 12 addresses and connects directly, ignoring proxy environment settings to prevent a second, unowned DNS lookup. If your network requires a proxy, use the c-ares build instead. Checked reload images and other platforms require c-ares for named hosts. A missing resolver produces a neutral greeting. The lookup has a five-second deadline; cancellation waits for transport cleanup. Only a successful response of at most 256 bytes with a recognized condition selects a weather scene. Missing support, errors and unknown conditions give a neutral greeting.

### Preview and display

Choose `clear`, `partly cloudy`, `overcast`, `rain`, `thunder`, `snow` or `fog`. Unknown conditions give a neutral sky. Use an empty second argument if you want a flag without a locality, e.g. `./target/program clear '' --snapshot`.

In an interactive ANSI terminal the little cloud bobs for about half a second, then the scene opens around it. Try resizing during the reveal: the cloud should stay centered and keep moving without a restart. On completion, the app restores the previous screen and prints one copy of the final frame in normal scrollback, with your prompt underneath. Ctrl+C restores the screen without leaving a partial frame. Reduced motion shows two stills and redraws them on resize.

The upper right shows the condition and locality. **LIVE** gives the local time the app dispatched its GET (24-hour clock, not the time the animation finished). **UNAVAILABLE** gives the attempt time when no usable forecast came back. **PREVIEW** and **OFFLINE** mean no request was made. Narrow windows use shorter labels; the greeting takes priority. Try `./target/program thunder London` for forked lightning or `./target/program rain Tokyo` for lighter showers.

 Viewports under four rows or over 320 columns, 160 rows or 20,000 cells fall back to plain text to bound the work per frame. Redirected output and `--plain` give a one-line greeting; `--snapshot` prints a full 54 by 15 grid without cursor controls.

`src/animation.op` starts the clock and forecast **after** the first write. Both send to one capacity-one mailbox. Only the renderer writes frames, and it joins the producers on exit. `src/live.op` selects the preview or passes a request adapter to `src/lookup.op`. Tests exercise the same request boundary and the consent pipeline with scripted transports.

The regular test suite uses virtual time, injected frame sinks and offline responses. After building, `python3 ../../tests/async_weather_preview.py` additionally checks real output on a private POSIX pseudo-terminal, including a resize, screen restoration and plain output. It needs no network or physical terminal.
