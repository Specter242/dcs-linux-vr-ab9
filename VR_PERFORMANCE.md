# DCS VR on Ryzen 7 9800X3D and Radeon RX 9070 XT

**Aim for 75 fresh frames per second at 75 Hz.** Each refresh gives the system
13.33 ms. Watch for instances where DCS keeps up on average but Monado
displays the previous image again.

## What to run

For a hands-on check on Specdesk, put on the Beyond, leave the AB9 clear,
and close any running VR session. Start with the normal 5 ms margin.

```sh
dcs-vr-record --runway 5
```

This starts the installed AH-64D Caucasus Runway Start quickstart through
the usual launcher with live gaze and controls. **Click Fly in the briefing.**
Press Pause/Break only if the simulation is still paused. Once it starts, look
straight ahead for two minutes, then spend one minute scanning both MPDs and the
TEDAC. Look for text shimmer, focus lag or a visible boundary during head
turns. Exit DCS normally. Repeat with `dcs-vr-record --runway 6` to test
frame reuse or `dcs-vr-record --runway 3` to test lower frame age.
The argument applies only to that session. Compare matching
full cockpit minutes and keep the moving and stationary observations
separate. The recorder has no mission hook, so use the displayed start
times to exclude loading. The timeline reports wake-to-latch age in ms.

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

Audit on December 29, 2026. The last logged flight with gaze was December 25. The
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

## Beyond 2e camera delivery

The installed go-bsb-cams v1.0.2 uses the LilliaElaine fork of mjpeg.
`NewLiveStream` sets a 50 ms interval and the HTTP handler sleeps that
long before reading each frame. The [camera patch](go-bsb-cams-dcs.patch)
sets the interval to 1 ms and listens on IPv4 loopback only. It keeps
the same camera format, JPEG processing and eye model. No DCS files or
OpenXR layers change. This build is for a tracker on the same computer.

On December 29 we ran Baballonia with the personal model in an isolated
network namespace on Specdesk. A local UDP receiver counted only
`/tracking/eye/LeftRightPitchYaw` messages on port 9020. Each run used
a fresh process, discarded the first second and measured eight seconds.
No camera imagery was saved. The sequence below includes a separate
check with the One Euro filter off.

| Streamer | One Euro | Gaze updates/s | p95 packet interval |
| --- | --- | ---: | ---: |
| Original | On | 17.46 | 70.55 ms |
| Rebuilt | On | 64.73 | 20.29 ms |
| Rebuilt | Off | 65.29 | 21.26 ms |
| Rebuilt | On | 65.07 | 20.36 ms |
| Original | On | 17.55 | 70.52 ms |

The in-game comparison used the Beyond at 75 Hz on the Apache runway.
Both flights used One Euro smoothing, the 5 ms Monado margin, legacy
DXVK binding, the VR GPU profile, 0.22 peripheral and 0.95 focus density,
FSR at 0.80 and 512 avionics. Count one gaze update per Baballonia
`eyeUpdates` increment. Each update produces two outgoing messages.

| Streamer | Gaze updates/s | Fresh FPS | Repeated latches | p99 wake to latch | Mean GPU use |
| --- | ---: | ---: | ---: | ---: | ---: |
| Original | 17.50 | 74.52 | 58 (0.64%) | 34.79 ms | 59.5% |
| Rebuilt | 62.32 | 73.68 | 158 (1.76%) | 40.96 ms | 60.6% |

Both windows cover approximately 30–150 seconds after the first AB9
telemetry frame. The original recorder started at control handoff, so its
window shifts by the 19.671 seconds between log markers. The rebuilt run
triggered directly on telemetry. These are single flights with uncontrolled
head motion. Delivery rose 3.56×, while the second flight repeated more
frames. Repeat in reverse order before attributing that cost to the camera.
Neither the counters nor Monado timings measure gaze accuracy or the delay
between eye movement and a visible focus change. Check fixation separately.

To reproduce the build, start at the repository root with Go 1.24.5 or
newer, a C compiler, pkg-config and the libusb 1.0 headers. The tested
build used Go 1.27.5. The patch is specific to the pinned source.

```sh
set -eu
patchfile="$PWD/go-bsb-cams-dcs.patch"
git clone --depth 1 --branch v1.0.2 https://github.com/LilliaElaine/go-bsb-cams.git
cd go-bsb-cams
test "$(git rev-parse HEAD)" = e1b1610598afbf0831864f8a9266859a93e28f47
patch -p1 --fuzz=0 < "$patchfile"
go mod download
go mod verify
go build -mod=readonly -trimpath -ldflags '-X main.gitVersion=v1.0.2-dcs-local' -o go-bsb-cams-dcs .
```

The build produces a separate executable. On Specdesk the tested copy is
beside the original under `~/.local/share/dcs-linux/eye-tracking/bin/`.
The original remains the default. Use the same `--port 8080` arguments
for either version and stop the camera service before switching.

## Closed-eye handling and panel clarity

For persistent drift with both eyes open, use the [standalone fixation check](gaze-calibration/README.md)
before testing any correction in DCS.

The installed OpenXR OSC receiver averages the two gaze vectors. It ignores
the separate eyelid message. Baballonia already weights vertical position by
eye openness, but its horizontal blend can retain part of a closed eye's
estimate. With one eye shut and the other reported 60% open, the shut eye
still contributes 20% of the mean yaw. Changing the order of the yaw values
would leave the average unchanged.

The optional [Baballonia patch](baballonia-wink.patch) checks each model
output before smoothing. A closure score of at least 0.65 excludes that
eye until it falls to 0.35 or less. During a wink the visible angles go
into both slots before and after filtering. This keeps bad angles out of
the filter history and prevents old estimates from moving the focus.
When both eyes are closed it stops submitting samples. Prolonged closure
can trigger the receiver's stale-gaze timeout or delay startup. These
thresholds are experimental. The patch makes no correction to normal
two-eye fixation and assumes no physical left/right mapping.

Use Baballonia `5dbd332bc7f94868ec9b11a1b9ebd3c28acb91be` with the
[September DCS changes](https://github.com/Specter242/dcs-linux-vr-ab9/blob/f7f95505f12659469a3eac52e1afce91242403e4/baballonia-dcs.patch)
already applied. From this repository, with `BABALLONIA` set to the
path of that source tree and the .NET 10 SDK available, apply the patch
and run the checks.

```sh
git -C "$BABALLONIA" apply --check "$PWD/baballonia-wink.patch"
git -C "$BABALLONIA" apply "$PWD/baballonia-wink.patch"
./test_wink_guard.sh "$BABALLONIA"
```

Build a separate copy of the tracker. Set `BABALLONIA_DCS_WINK_GUARD=1`
only for the test process. The default path is unchanged. With the head
still, fixate on one label, close and reopen each eye separately, then
repeat off-center. Compare the size of the focus jump and the time to
settle. Check for drift with both eyes open separately.

For printed cockpit labels, keep textures at High and avionics at 512.
The avionics control changes the displays. Compare FSR at 0.80 with
upscaling off, retaining TAA, focus density, peripheral density and the
same tracker build. Read the same panel straight ahead, then glance at
it without turning. Compare fresh frames and repeats after each run.
If only oblique labels are soft, test anisotropic filtering separately.
This DCS build maps 16× to `anisotropy = 4`. The performance preset
writes `8`, outside the menu range. Its effective filtering is unknown.

## Temporary panel comparison

Run `dcs-panel-test fsr --check` or `dcs-panel-test native --optimized --check`
to verify the setup without starting VR. Each actual run queues itself and
launches the 5 ms Apache runway test. Clear the AB9, click Fly, unpause if
needed, then exit DCS normally after each flight. Use the same mission,
headset fit and scan pattern. Compare the same printed labels straight on
and at an angle. Record whether softness persists after gaze settles.

1. Run `dcs-panel-test fsr` with the stock tracker for the control.
2. Run `dcs-panel-test fsr --optimized` with the experimental tracker.
   Compare gaze responsiveness and repeated frames before changing graphics.
3. Run `dcs-panel-test native --optimized` with exactly the same tracker.
   This disables DCS upscaling at the current QuadViews densities. Keep
   the focus size, sharpening, TAA, textures and display resolution unchanged.
   Repeat in reverse order before drawing conclusions.

Both graphics modes use 16× anisotropic filtering. The wrapper backs up
Saved Games options in the private panel run directory, restores its own
settings on exit and preserves unrelated edits. A forced kill can bypass
cleanup. Check the backup before restoring anything by hand. The normal
quality preset is unchanged. The optional test launcher skips the stock
eye helper for one process and uses temporary tracker settings. The fast
build keeps the usual filter and CPU inference settings. It removes the
sender polling delay, reuses image planes, writes normalized pixels directly
to the input tensor and decodes only the bytes in each JPEG.

During an optimized flight, `dcs-gaze-recenter` asks for two seconds of
steady straight-ahead fixation with both eyes open. Use the same recenter
procedure in both graphics runs. The tracker updates both eyes together
before filtering. Rejection retains the previous correction. Each axis
is limited to 8°, with at least 15 paired open samples, 60% coverage,
no frame gap over 200 ms and a 3° limit on the 90th percentile radius.
A successful correction lasts until the next successful request or exit.
The wrapper never activates experimental weights or wink classification.
None of these tools writes Eagle Dynamics installation files. Confirm
multiplayer integrity in DCS before adopting any configuration.

## December 29 runway measurements

**Keep 5 ms for now.** It averaged 74.62 fresh FPS with 43 repeated
images in two minutes. At 6 ms, one run was better and one was worse
than both 5 ms runs. The average increase was 0.07 fresh FPS at a cost
of 0.93 ms in mean wake-to-latch age. At 3 ms, age fell by 1.50 ms and
there were 26 additional repeats. No margin change was installed.

| Run in order | App FPS | Fresh FPS | Repeats | Reuse | p99 completion interval | Mean age | p99 age |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 5 ms A | 74.72 | 74.57 | 24 | 0.53% | 16.24 ms | 19.79 ms | 33.15 ms |
| 3 ms A | 74.75 | 74.50 | 30 | 0.67% | 16.36 ms | 17.85 ms | 32.29 ms |
| 3 ms B | 74.63 | 74.32 | 39 | 0.87% | 16.37 ms | 18.62 ms | 34.25 ms |
| 5 ms B | 74.82 | 74.68 | 19 | 0.42% | 16.39 ms | 19.67 ms | 32.34 ms |
| 6 ms B | 74.65 | 74.52 | 29 | 0.64% | 16.52 ms | 21.10 ms | 34.81 ms |
| 6 ms D | 74.92 | 74.87 | 8 | 0.18% | 15.61 ms | 20.24 ms | 24.31 ms |

On Specdesk, each fresh launch of DCS 2.9.34.31370 loaded the same AH-64D
Caucasus Runway Start mission. The first four measured runs used a byte-identical
copy of the installed mission. The follow-up used the installed path.
Capture began at 30 seconds of simulation time and lasted 60 seconds.
The pilot used to establish process detection and two interrupted 6 ms
launches (A and C) are excluded. The 6 ms runs were separate follow-ups to the
5/3/3/5 sequence. Small differences can reflect run order and variance.

The physical Beyond was stationary with Lighthouse tracking. The test
prefix used fixed 40% focus, two 560² and two 968² views, FSR 0.80 and
the usual desktop refresh rates. The 9070 XT at `0000:03:00.0` reported
its VR power profile. Run averages spanned 64.9–65.9% GPU utilization
and 13.52–13.77 GiB VRAM. A temporary Saved Games hook in the isolated prefix
unpaused and exited the mission. This test disabled gaze, audio, controller
access, force feedback and telemetry. The Rust process waiter ran in each
case. This measures pacing in a light cockpit scene. It cannot measure
the effect of the Rust helpers, head movement or a busy server.

In the two 5 ms windows, the frames pending at a repeat averaged
16.33–16.95 ms from begin to submission, compared with 11.59–11.70 ms
for other completions. Wake to begin was also longer. From submission
to observed completion, the corresponding means were 0.58–0.59 ms and
0.65–0.66 ms. Investigate the earlier part of the frame first if the
same pattern appears with live gaze. This interval can include GPU waits.
The application timing alone cannot assign the delay to the CPU.

The launcher logged one OpenXR `xrBeginFrame without xrWaitFrame`
message during startup. Older launch logs also show it. It did not
prevent rendering and its relationship to any repeat is unknown.

## September 29 historical comparison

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
results used a different DCS build and settings.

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
4. If frame reuse remains high, isolate the cost of one graphics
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
