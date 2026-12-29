# DCS VR on Ryzen 7 9800X3D and Radeon RX 9070 XT

**Aim for 75 fresh frames per second at 75 Hz.** Each refresh gives the system
13.33 ms. The most promising work is to reduce the time and variability between
DCS submitting an image and Monado seeing it complete. Measure this first on
the current build. Historical results below predate the Rust helpers.

## What to run

With the direct Beyond launcher installed and the previous VR session closed,
run `dcs-vr-record`. Fly normally and exit DCS. The terminal prints one row
per minute for each rendering session. The private run directory under
`~/.local/state/dcs-linux/metrics/` contains the raw Monado stream, a JSON
timeline, requested overrides and launcher hashes. A null override means the
launcher's default applies. Recording uses [Monado's metrics facility](https://monado.pages.freedesktop.org/monado/metrics.html).
Ordinary `dcs-vr` launches skip recording. Keep the raw files private.

The timeline starts at the first latch, includes loading and pauses, and
reports partial final minutes. Compare the same warm in-cockpit section.
A minute without latches is omitted. Sparse minutes can show unavailable
statistics. A session ID alone cannot identify the game if an overlay is
also running.

## Installed dependencies and port decisions

Audit on December 29, 2026. The last logged flight was December 25. The
[August guide](PUBLIC_GUIDE.md) documents the older fallback. The
[launcher and GE11 patches](https://github.com/Specter242/dcs-linux-vr-ab9/tree/7b2b54f4)
are on a separate branch. The deployed launcher also has local tuning.

| Stage | Active path and priorities |
| --- | --- |
| Host | 8 cores, 16 threads, 64 GB RAM, dedicated ext4 NVMe, CachyOS 7.4.0-6, KDE Wayland, 16 GB RX 9070 XT and integrated Radeon. Identify the GPU by PCI address. Keep both monitors, the direct display lease and restoration logic working. |
| Launch | KDE → Bash → private UMU 1.4.4 → Steam runtime / pressure-vessel → GE-Proton11-7-DCS-MFD in prefix-ge11. SteamVR supplies the Lighthouse driver. Full SteamVR and GE10 are fallbacks. Rust now waits for UMU or Monado to exit. Mounting, update management, controller recovery, OpenXR selection and cleanup stay in the launcher. |
| Game | Standalone DCS 2.9.34.31370 MT, D3D11 and OpenXR. The proprietary engine and aircraft code stay stock. Tune with supported settings. The December profile uses TAA, FSR 0.80, pixel density 1, maxFPS 0, medium visibility, LOD 0.6, minimum terrain textures and 60 km preload. |
| Graphics | GE11 DXVK 3.1.0 based on 6019309 plus the Apache repair → Vulkan loader 1.4.370 → Mesa RADV 26.3.3 → amdgpu. The prefix D3D11 binary matches the dedicated local GE11 build. The nested dxvk-mfd-fix checkout targets GE10. Its repair runs during texture creation. A port would mainly affect loading. Retain legacy descriptor binding for MPD/TEDAC compatibility, normal barriers and warm caches. |
| VR | Wine OpenXR bridge → native OpenXR loader 1.1.60 → Monado r1360 (94c000177), up from r1356 in the last flight → Beyond 2e, Lighthouse, 75 Hz. Compute compositor at 100%, minimum frame period enabled, 5 ms app margin requested when starting Monado. WayVR and its PipeWire desktop capture are off by default. The GPU VR profile request can fail if privileges are unavailable. |
| Foveation | OpenXR-Eye-Trackers 1.3.0 and Quad-Views-Foveated 1.1.3 with continuous feather. The latest log confirms gaze and quad views. Density 0.22 peripheral and 0.95 focus, 40% × 40% focus, smoothing 0.18, sharpening 0.70, turbo off. DCS created two 560² and two 968² swapchains. The 966² focus recommendation was rounded up. Fewer input pixels do not eliminate four-view drawing, resolving, composition or synchronization. |
| Gaze | Beyond USB → go-bsb-cams 1.0.2 → local MJPEG port 8080 → patched Baballonia desktop (.NET, OpenCV, ONNX Runtime, personal model) → direct OSC UDP 9020. The Python OSC bridge is inactive. The December log records about 17.5 accepted gaze updates/s over 69 minutes. Near shutdown, 73,267 pipeline frames yielded 73,263 outputs. Check source arrival and decode latency before replacing inference. A Rust capture adapter could avoid MJPEG work if measurements justify maintaining the camera protocol. Gaze cadence and rendering FPS are distinct. |
| Flight controls | VIRPIL and MFG via Proton HIDRAW, MOZA AB9 via hid-universal-pidff and Wine evdev for native FFB. Bash handles template copies. Rust follows new log bytes during flight. Keep AB9 out of HIDRAW. |
| Supplementary effects | Saved Games LuaSocket exporter → localhost UDP 34399/34400 → Python profile and telemetry services, copied presets, serial/evdev. The installed Lua already skips unsupported gauge refreshes and backs off on refused telemetry sends. A Rust mixer would need identical replay, effect expiry, stop, arming and 15% cap tests. Leave motor behavior unchanged. The C probes are manual diagnostics. |
| Non-rendering tools | Python eye health, quality profiles and feather installer, systemd user units, udev, native C OpenXR pose probe, jq, KScreen and updater run mainly at startup or on demand. Retain them. The old Python benchmark assumes a single GPU. The Rust sampler supports both AMD adapters. |

## Where the time went

The Rust decoder reproduced the saved metrics for all ten September 29
AH-64D Caucasus runway windows. These were 60-second captures on DCS
2.9.29.27468. August's displayed FPS cannot establish fresh frame delivery.
The two clear-profile repeats illustrate why a larger pacing margin needs
a latency check.

| Clear profile repeat | App FPS | Fresh FPS | Reuse | p99 completion interval | p99 wake to latch |
| --- | ---: | ---: | ---: | ---: | ---: |
| 2 ms margin | 74.78 | 68.31 | 8.91% | 19.81 ms | 33.05 ms |
| 3 ms margin | 74.48 | 71.63 | 4.49% | 19.62 ms | 35.26 ms |

The first 3 ms trial also had a 924 ms stall. Keep outliers visible. These
results cannot predict how the current 5 ms configuration performs.

At 2 ms, 202 of 401 repeated latches had the next non-discarded application
frame complete within the following millisecond. One was already complete.
The other 400 pending frames took 4.31 ms on average from submission to
completion versus 2.40 ms for the other 4,087 frames. Wake lateness averaged
0.011 and 0.009 ms respectively. Compositor GPU time averaged 0.17 ms.
In a separate, uncontrolled feather test, minutes beginning at 300 and 360
seconds showed 75 app FPS and 62.73 and 63.18 fresh FPS. Pending frames
averaged 7.73 and 7.85 ms after submission versus 4.40 and 4.45 ms for
the other completions. No shader A/B conclusion follows from those windows.

[Monado latches an application image](https://monado.pages.freedesktop.org/monado/frame-pacing.html)
before presentation. Fresh FPS counts changes of image ID divided by time
between first and last latch. Wake-to-latch age includes repeats. These
measures cannot determine motion-to-photon latency. Completion after
submission can include GPU work, queuing, synchronization and observation
delay. It cannot identify a single slow shader. Each pending frame counts
once per window even during a long stall. The timing association cannot
establish that shifting a deadline would have saved the frame.

## Experiment order

1. Alternate `dcs-vr-record` and `DCS_RUST_HELPERS=0 dcs-vr-record` in an
   A/B/B/A order. Hold mission, head position, gaze, warm-up, refresh,
   graphics and overlay constant. Repeat with a heavy mission separately.
   Keep only changes that preserve MPD/TEDAC readability, gaze and controls.
   Expect small background CPU savings from these helpers.
2. Compare the installed 5 ms margin with
   `U_PACING_APP_MIN_MARGIN_MS=3 dcs-vr-record` after a full Monado exit.
   The [app pacer](https://gitlab.freedesktop.org/monado/monado/-/blob/94c000177/src/xrt/auxiliary/util/u_pacing_app.c)
   changes wake lead and can change which refresh it targets. Favor a
   repeatable increase in fresh FPS with acceptable p99 age and no longer
   repeat runs. Keep the in-game frame cap off.
3. Compare the current GPU profile request with
   `DCS_GPU_POWER_PROFILE=auto dcs-vr-record`. Check actual clocks, load,
   VRAM and GTT during matched segments. On the clear repeat, mean VRAM
   was 14.52 GiB and mean GPU load 73.8%. Neither rules out short spikes.
4. If post-submit delays still dominate, isolate the cost of one graphics
   setting at a time. First compare FSR scale at fixed gaze settings. Then
   profile DXVK fence waits, GPU queues and the QuadViews resolve in an
   offline test. Change DXVK or the compositor only once the slow operation
   is localized. A complete Rust D3D11 or Wine replacement would have to
   reproduce shader translation, synchronization, OpenXR and controller
   behavior. Replacing those layers would confound the comparison.

## Multiplayer boundary

The Rust helpers run as Linux processes. They read process status, log data,
sysfs counters and Monado records. No DCS file, Saved Games script, texture,
Proton library or OpenXR layer needs to change. Existing binding recovery
still writes only user profiles. Leave the old on-disk texture replacement
and experimental RWR cockpit patches disabled. A pre-existing Saved Games
RWR sound plugin is present on the audited system. Both F-16 cockpit scripts
match the current updater inventory.

All 114,917 updater entries were accounted for by size, including a
case-only directory spelling difference on Syria. SHA-256 matched the
updater for 12,992 files checked, including Lua, executables, DLLs, shader
files, the ten Apache atlases and that Syria asset. This was a targeted
local check. The updater database cannot certify a multiplayer pass.
[Server owners can enforce pure scripts](https://forum.dcs.world/topic/311145-changes-to-scripts-fail-integrity-check-again/page/2/).
Verify with a normal join to the intended strict server after changes or
updates. No server join was attempted here.

## Building and reproducing

Use Rust, Cargo and Linux with pidfd support. The optional recorder expects
the existing direct launcher, Bash, procps, jq, coreutils and column.
The Rust decoder uses a subset of the [Monado v1 schema](https://gitlab.freedesktop.org/monado/utilities/metrics/-/blob/main/proto/monado_metrics.proto).
It needs no Python protobuf package or generated descriptor.

```sh
cargo build --release --locked
cargo test --locked
python3 -m unittest -v test_runtime.py
```

Install the three release executables and `dcs-vr-record` under
`~/.local/bin`. The recorder and analyzer also work without enabling the
two runtime helpers. For a compatible existing GE11 launcher, back up
`dcs-linux` and `dcs-input-sync`, then check the patch before applying it.
Skip this step on the audited machine where it is already installed.

```sh
patch -d "$HOME/.local/bin" --dry-run --fuzz=0 -p1 < dcs-runtime.patch
patch -d "$HOME/.local/bin" --fuzz=0 -p1 < dcs-runtime.patch
```

The launcher checks both processes again after the waiter returns. The
input watcher uses a single matching DCS process, checks a 256-byte overlap
and reads appended bytes at the existing three-second cadence. Ambiguous
processes or unavailable helpers use the shell fallback. Set
`DCS_RUST_HELPERS=0` for the original behavior.

For optional synchronized hardware sampling, run `dcs-vr-metrics devices`
and capture during the desired mission segment in a separate terminal.
Use the actual DCS PID and a fresh filename. On this machine the 9070 XT
is at `0000:03:00.0`. Omit `--pci` to infer the GPU from DRM descriptors.
After closing VR, analyze with the matching recording.

```sh
dcs-vr-metrics capture --pid "$DCS_PID" --pci 0000:03:00.0 --seconds 60 \
  --label warm-runway --output runway.json
dcs-vr-metrics analyze --metrics "$RUN/session.protobuf" --capture runway.json
```

Use `--session ID` when multiple applications rendered in the window.
The hardware sampler reads whole-device counters once per second and
reports process CPU use in units of one core. It cannot detect pauses.
