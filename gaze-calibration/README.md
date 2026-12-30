# Beyond 2e fixation check

Run `dcs-gaze-session --camera fast --passes 2` on Specdesk with the Beyond seated normally, both
Lighthouse stations green and DCS and SteamVR closed. Keep your head steady,
look at the small white center of the ring with both eyes and follow it as
it moves. Blink normally. After the 37th target the dot stays in the center.
Follow each prompt and return your gaze to the dot. Close the named eye,
open both, close the other eye, then open both. Hold each position until
the prompt changes. Each cue lasts three seconds, with the first half for
reading and settling. If you cannot comfortably close one eye, keep both
open and let the checks finish. The report will flag the missing wink.

Allow about 75 seconds per pass after tracking starts. Keep the headset in
place through the brief gap between passes. The test may hold a target
longer if the readings are unstable. No controller or Fly button is involved.

Compare the passes for repeatability before applying anything. For the
original camera comparison, run `dcs-gaze-session --camera stock`. The
default is one pass with the fast streamer. The temporal model sees four
frames, so different rates cover different amounts of eye movement.
Keep each candidate with the model and camera build that produced it.

If noisy fixations prevent completing the grid, run
`DCS_GAZE_DIAGNOSTIC=1 dcs-gaze-session --camera fast --passes 2`.
This measures targets even when the 90th-percentile radius exceeds 3°.
The blink, sample count and timing checks still apply. Diagnostic reports
have `diagnostic_only: true` and `accepted: false`. They can include estimated
corrections for analysis, but the test never writes a candidate in this mode.

The launcher uses the GPU queue and Monado. Private network and process
namespaces isolate the camera and unfiltered gaze stream and clean up the
tracker on cancellation. Baballonia runs under Xvfb with a temporary settings copy and a
temporary bind mount of the patched assembly. The OpenXR runtime selection
applies to the process. The test leaves normal launches, the personal ONNX
model and the simulator installation unchanged.

## What the check measures

The Rust application displays a head-relative OpenXR target two meters away.
The 25 fitting locations span ±16° horizontally and −17° to +12° vertically.
Each model channel gets an independent quadratic correction. Both maps
target the direction from the center of the headset to the same visible
point. This estimates a shared foveation direction at one distance. It
doesn't model changes in convergence at other distances.

For each output axis the version 2 profile stores six coefficients in
the order `1, x, y, u², uv, v²`, where x and y are raw angles in degrees.
The variables u and v are x/20 and y/20 clipped to [−1, 1]. Clipping
limits the nonlinear correction outside the grid. The solver regularizes
the three curvature terms and downweights targets with initial residuals
above 2° on a second fit. Validation targets and wink samples never
participate in fitting. This calibrates the existing model output without
retraining the model or adding a smoothing delay.

The application samples after a settling period and rejects blinks,
nonfinite packets, insufficient coverage and unstable fixations. Each target
contributes one median reading. Ten new locations, including two 17° below
center, and two returns to center check the maps without refitting.
These are conservative experimental
thresholds, subject to validation on the physical headset.

* Reject more than 2° of center movement on either channel.
* Reject corrected 90th-percentile error over 3° or any error over 5°.
* Allow at most 0.15° regression in median or 90th-percentile error on either
  eye or the combined estimate. Require at least 0.25° lower combined median.
* Reject implausible transforms, including axis reversal or missing movement.
* Both winks must identify distinct closed channels. At least 60% of sampled
  frames per cue must match, with 15 usable observations spanning at least
  500 ms. A closed channel must read at least 0.65 closure while an open
  channel must read at most 0.35. Visible channels must have at most 3°
  of 90th-percentile scatter. Each visible eye must stay within 3° of center
  and shift at most 2° between the wink and reopening.

The printout gives the private run directory under
`~/.local/state/dcs-linux/calibration`. Check `session.json` for the model
filename, hashes of the model, tracker and camera, and confirmation of
model startup from `tracker.log`. The launcher stops if the selected model
is missing or the tracker falls back to its default. The calibrator saves
`result/report.json` on completion and on handled session errors. The
second pass uses `result-2/report.json`.
No eye images or raw packet history are saved. Treat the report and profile
as personal data. In the report, channel order follows the model.

* `wink_check` records the four prompts. `left_channel` and `right_channel`
  give one-based model slots inferred from distinct closures, assuming
  the named eye was closed each time. `left_open` describes the left eye
  during the close-right prompt and vice versa. The estimate assumes
  the wink guard uses the visible eye. It excludes the closed gaze angle
  and does not measure the final rendered focus position.

* `center_offsets_deg` contains the three center visits, each with two
  horizontal/vertical pairs. Positive angles point right and up.
* `center_span_deg` measures the largest separation between those visits.
  `fixation_p90_radius_deg` measures within-target scatter per channel.
* `targets_deg` and `median_deg` pair each target with the two channels'
  readings. `median_closure` includes suspected blinks after settling.
  `usable_median_closure` uses only frames with both eyes open.
  `fitted_coefficients` preserves rejected maps for diagnosis once all
  fitting targets have been completed. A singular fit has a null entry.
* `failed_attempts` lists unstable or incomplete targets. Packet and
  suspected eye-closure counts include the settling time. Usable frames and
  scatter exclude it. A null radius means too few usable readings to assess
  stability. If three attempts fail on one target, the report gives the
  reason and the number of targets completed. No profile is written.
* Rows in `raw_deg` and `corrected_deg` are channel one, channel two and the
  combined gaze estimate. Columns are median, 90th percentile and maximum
  residual in degrees. The estimate uses Baballonia's separate lid weighting
  for pitch and yaw at steady fixation, without temporal smoothing.
  This test does not measure eye-to-photon latency or long-term drift.

Only a passing run writes `result/candidate.json`. No profile activates
automatically. Use a separate patched Baballonia process with
`BABALLONIA_DCS_CALIBRATION_FILE` set to the absolute candidate path for
a comparison. Also set `BABALLONIA_DCS_WINK_GUARD=1` in that process
to exclude closed-eye readings as tested. Leave both variables unset to
roll back. The adapter accepts version 1 linear profiles and version 2
quadratic profiles. It validates
the file and transforms the two gaze estimates before filtering and wink
handling. Invalid profiles stop that test process. Leave
`BABALLONIA_DCS_CALIBRATION_STREAM` unset outside calibration.

## Build

Use a copy of the [September tracker source](../VR_PERFORMANCE.md#closed-eye-handling-and-panel-clarity)
with its DCS changes and initialized HyperText.Avalonia submodule. Starting
from the repository root, apply both patches in this order. The checks use
.NET 10 and the adapter test needs a free loopback UDP port 19021.

```sh
git -C "$BABALLONIA" apply "$PWD/baballonia-wink.patch"
git -C "$BABALLONIA" apply "$PWD/baballonia-calibration.patch"
./test_wink_guard.sh "$BABALLONIA"
./test_calibration_adapter.sh "$BABALLONIA"
dotnet build "$BABALLONIA/src/Baballonia/Baballonia.csproj" -c Release
cargo test --manifest-path gaze-calibration/Cargo.toml --locked
cargo build --manifest-path gaze-calibration/Cargo.toml --release --locked
```

The launcher assumes the September desktop runtime under
`~/.local/share/dcs-linux/eye-tracking/baballonia-20260929`, the
[fast camera binary](../VR_PERFORMANCE.md#beyond-2e-camera-delivery), Python 3,
Bubblewrap, Xvfb, OpenXR, Vulkan and the existing native headset readiness tool.

```sh
install -Dm644 "$BABALLONIA/src/Baballonia/bin/Release/net10.0/Baballonia.dll" \
  "$HOME/.local/share/dcs-linux/eye-tracking/calibration/Baballonia.dll"
install -Dm755 gaze-calibration/target/release/dcs-gaze-calibrate "$HOME/.local/bin/dcs-gaze-calibrate"
install -Dm755 gaze-calibration/run-calibration "$HOME/.local/bin/dcs-gaze-session"
dcs-gaze-session --check
```
