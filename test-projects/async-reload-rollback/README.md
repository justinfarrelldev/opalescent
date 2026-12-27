# Checked async reload: native-host rollback probe

From the repository root, on Linux, macOS, or Windows with the normal host
compiler/linker and LLVM 14 already available, run:

```text
cargo test --locked --offline --test async_reload_host -- --exact tests::checked_reload_rolls_back_on_the_native_host --nocapture
```

Use Cargo's native host target. For Windows MSVC, run from a Developer Command
Prompt with the LLVM 14 development files configured. For macOS the host `cc`
must be able to link a `.dylib`. Drop `--offline` only if your environment
allows dependency downloads and the locked dependencies are not cached.

The probe stages a private copy of these Opalescent sources, then drives the real
`AsyncProjectHost`. The blocking provider preserves the public signature, but
introduces a blocking `print` on the importing entry's scheduler path. Its
rejection must leave the active generation runnable both before and after a
compatible replacement. Every run reads a managed module value after a yield;
the outputs must be `original`, `original`, `replacement`, `replacement`. The
probe also checks that the staging directory of each retired image is removed.

## Supplemental Windows loader coverage

Use a short staging directory: both absolute DLL paths, including their terminating NULs, must fit in `MAX_PATH`. The probe rejects longer paths before calling the loader.

On Linux with MinGW, `x86_64-w64-mingw32-objdump`, Wine and a prepared disposable
`WINEPREFIX` outside the repository, run:

```bash
OPAL_TEST_WINE_RELOAD=1 cargo test --locked --offline --lib \
  compiler::reload::tests::checked_reload_mingw_image_exports_only_the_validated_wrapper \
  -- --exact --nocapture
```

Look for `linked ... byte PE generation`; the upstream unit test skips if MinGW
is unavailable. The Linux compiler rejects the blocking provider and builds
three DLLs for `tests/async_reload_windows.c`. The probe checks that both admitted
versions work while mapped together, and that each mapping unloads by full path.
Running that same PE probe on Windows checks the real Windows loader, but still
uses cross-built DLLs. Neither it nor Wine substitutes for the native compiler
and checked rollback test above. The native test must also be run separately on
macOS to obtain Mach-O evidence.
