# Linux port (experimental)

`GGScannerOCR` is the native Linux executable, with the shared GUI and CLI.
Linux builds are CI artifacts, not additional public release downloads. CI
packages the executable and this guide in a tar.gz to preserve Unix executable
permissions. Public Windows downloads are `GGScanner.exe`, `GGScannerOCR.exe`,
and `update.json`, plus old-name compatibility copies until 2026-11-21.
Do not run a Windows updater asset on Linux.

## Gamescope controller

On Linux the game is controlled through a **gamescope** instance:

- **Capture**: `gamescope_pipewire` (Wayland on `$XDG_RUNTIME_DIR/gamescope-<n>`)
  advertises the PipeWire node of the gamescope main output; `wl_output`
  advertises its size. Frames are read directly from the session PipeWire daemon
  (`gamescope_pipewire.c` is a port of MaaFramework's `PipeWireScreencap`).
- **Input**: libei connects to the gamescope EIS socket
  `$XDG_RUNTIME_DIR/gamescope-<n>-ei` and emulates a virtual absolute pointer,
  buttons, wheel and keyboard in gamescope's output coordinate space (port of
  MaaFramework's `EiInput`).

There is no window discovery, focus activation, X11/XWayland dependency,
`/dev/uinput` permission requirement or ydotool daemon. The whole gamescope
output is the game surface, so coordinates are always `(0, 0) .. (width, height)`
and window-manager tiling cannot offset clicks.

| Mode | Linux implementation | Validation limit |
| --- | --- | --- |
| Genshin characters, weapons, artifacts, achievements OCR | gamescope PipeWire capture + libei input, existing scanners and GOOD v3 export | Requires a live gamescope session |
| Genshin manager and HTTP scan API | Same controller and job/cache contracts | Core/API tests; no live lock/equip run in CI |
| Star Rail characters, light cones, relics OCR | Same controller, shared OCR/scanner and HSR-Scanner v4 export | Experimental; simulated tests |
| Star Rail attended relic manager | Same controller and journal/plan rules | No live-game mutations tested in CI |
| Packet capture | Genshin: libpcap 1.10+ and `CAP_NET_RAW`; Star Rail: Windows only | Genshin: packet decoding observed during a live login |
| HDR | Unsupported | Use SDR |
| Self-update | Skipped on Linux | Rebuild or replace the native binary manually |

## Launching the game under gamescope

The gamescope output must be **16:9** and the game must render into gamescope.
For example, with Lutris/Steam launch options:

```sh
gamescope -W 1920 -H 1080 -w 1920 -h 1080 -f -- %command%
```

A smaller nested output works too, for example
`gamescope -w 1280 -h 720 -b -- ...` (the detected output is 1280x720). The
negotiated PipeWire frame size must match the `wl_output` size; mismatches are
reported as an initialization error. Genshin requires the Simplified Chinese
client and 16:9; Star Rail retains its existing language, semantic-validation
and minimum-size rules.

If several gamescope instances are running, select one explicitly:

```sh
GGSCANNER_GAMESCOPE_DISPLAY=1 ./target/release/GGScannerOCR
```

List running instances, inspect the PipeWire node/EIS socket/size, and test
capture or input without starting a scan:

```sh
cargo run -p yas_core --example gamescope_probe
cargo run -p yas_core --example gamescope_probe -- capture out.png
cargo run -p yas_core --example gamescope_probe -- click 960 540
cargo run -p yas_core --example gamescope_probe -- scroll 1
cargo run -p yas_core --example gamescope_probe -- key c
```

## Build and launch (Ubuntu 24.04, x86_64)

Build dependencies include PipeWire development headers (the C capture shim
links `libpipewire-0.3`); libei is loaded dynamically at runtime and needs
`libei.so.1` on the loader path (or `GGSCANNER_LIBEI_PATH`).

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libssl-dev \
  libpipewire-0.3-dev libspa-0.2-dev libwayland-dev libxkbcommon-dev \
  libpcap-dev fonts-noto-cjk
rustup toolchain install 1.95.0 --profile minimal --component rustfmt
git lfs pull
cargo build --locked --release --bin GGScannerOCR
./target/release/GGScannerOCR
./target/release/GGScannerOCR --all
./target/release/GGScannerOCR star-rail --help

# Packet capture build (Genshin only on Linux):
cargo build --locked --release --features capture --bin GGScanner
sudo setcap cap_net_raw=ep ./target/release/GGScanner
./target/release/GGScanner  # start capture before logging into the game
```

Reapply `setcap` after replacing or rebuilding `GGScanner`. If Achievements
is selected, open the in-game Achievements screen when prompted. Capture reads
interfaces that expose Ethernet frames. If the game routes through a VPN that
does not expose Ethernet frames, check the startup log for skipped interfaces
and their reasons.

For website continuous import, open Genshin **Manager** in `GGScanner`, enable
**Continuous Sync (Capture)**, and click **Start server**. See
[Continuous capture API](CONTINUOUS_CAPTURE.md).

Do not launch the GUI with `sudo`. System CJK fonts are discovered through
fontdb only on Linux. Missing fonts should be installed through the
distribution, for example `fonts-noto-cjk` above.

ONNX Runtime detection uses `ORT_DYLIB_PATH`, an executable-adjacent
`libonnxruntime.so`, then the system loader (ONNX Runtime 1.22). Otherwise the
GUI downloads it; the CLI prompts first. See [download policy](DOWNLOADS.md).

## Input and cancellation

Input goes through gamescope's EIS socket using libei. Gamescope must be built
with libei input emulation (the standard NixOS/Steam builds are). If
`libei.so.1` is not found by the loader, set `GGSCANNER_LIBEI_PATH` to the
library path. Pointer coordinates are clamped to the gamescope output; no
pointer readback or acceleration compensation is needed because absolute motion
is delivered directly to gamescope.

Because the EIS sender cannot observe the physical mouse, **right-click
cancellation is unavailable on Linux under gamescope**. Use the GUI Stop button
or another cancellation token source. Star Rail rejects geometry drift and
loss of the gamescope instance before sending more input.

## Tests

```sh
cargo test -p yas_core --features ort --lib
cargo test -p genshin_scanner --features capture --lib
cargo test -p hsr_scanner --lib
cargo test -p good_tools_app --features test-as-invoker --lib
cargo test -p good_tools_app --features test-as-invoker \
  --test appearance --test gui_layout --test gui_feedback --test shared_games
```

The live gamescope path is exercised with `gamescope_probe` and a real or
headless gamescope instance; CI covers unit/API/shared behavior without a live
gamescope session.
