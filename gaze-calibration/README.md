# Beyond 2e fixation check

## Adaptive validation after the three placements

This experimental test runs the Rust predictor alongside the standalone
OpenXR dot task. After three known startup fixations, it uses only the
current 222-value feature packet, its receipt time and past readings. The user sees the dot, and DCS receives no output. The launcher
checks the model, camera, tracker, probe and calibrator hashes before starting.
Keep the coefficients, features and reports private.

Wear the headset normally and follow the dot with both eyes. The first
three points are center, left and right. Keep following the dot through
nine validation points. Close and reopen each eye when prompted. After the last open
prompt, **follow the dot again** as it moves right, down, left, up and back
to center. Keep both eyes on the final dot until it disappears. The sequence
takes about 75 seconds after tracking starts, plus any retries. Blink normally.

Prepare with the same model and camera used for the three placements.
Set `series` to the completed short series, `history` to the earlier
two-pass session and `refit` to the subsequent one-pass recording. The
third placement's final recovery must be a confirmed center fixation with
both eyes open. This training recipe uses that confirmation as a label.
These commands assume the installed optimized build described below.

```sh
dest="$HOME/.local/share/dcs-linux/eye-tracking/calibration"
model="$(jq -r .EyeHome_EyeModel ~/.config/ProjectBabble/ApplicationData/LocalSettings.json)"
trial="$(mktemp -d "$HOME/.local/state/dcs-linux/calibration/adaptive-check-XXXXXXXX")"
offload run --light --label 'DCS: prepare adaptive validation' -- bash -ec '
  [[ "$OFFLOAD_HOST" == local ]]
  export OPENBLAS_NUM_THREADS=1
  py="$1/fit-env/bin/python"
  "$py" "$1/adaptive_fit.py" "$2" "$3" "$4" "$5" "$6/gaze.json"
  "$py" "$1/wink_fit.py" "$3" "$6/wink.json"
  "$py" "$1/adaptive.py" freeze "$6/gaze.json" "$6/wink.json" "$3" "$6" "$HOME/.local/bin/dcs-gaze-calibrate"
' _ "$dest" "$model" "$series" "$history" "$refit" "$trial"
dcs-gaze-session --check --adaptive-check "$trial/adaptive.json"
```

With a fresh headset fit, use
`dcs-gaze-session --adaptive-check "$trial/adaptive.json"`.
Each pass uses fixed model coefficients. The startup measurements apply
only to this run. The scorer replays the accepted calibration windows, then
checks the live estimates against Rust predictions from the unlabeled
validation stream. The `startup` field of `adaptive-report.json` records
whether the fit was applied, each eye's offset and mean error in degrees
(right then left), and the initial right-eye weight. Compare `live` with
`without_startup` for the same nine validation points, eight cues, five
post-wink targets and ten two-second recovery windows. Neither score includes
startup frames. Rejected attempts and settling frames supply no calibration
labels. Older ten-point recordings use the separate center replay instead.

### What the predictor learns

* The first 7.2 seconds measure gaze at center and eight degrees to each
  side. Each accepted fixation gets equal weight. The tracker subtracts
  the mean offset for each eye, then combines the error forecast with a
  starting weight of 30–70% based on each eye's error before subtraction.
  When the measured preference conflicts with the eyelid signal, the
  tracker reduces or suppresses the post-wink pitch and weight adjustments.
  Sparse or unstable capture windows repeat. If open-eye data are insufficient,
  offsets exceed eight degrees per axis or the three estimates disagree by
  more than four degrees from their mean, the test falls back to the
  uncalibrated predictor and reports `startup.applied` as false.
* Each frame gets a per-eye correction from both eyes' features. A second
  regression predicts the size of each eye's error using examples scored
  outside their training session. These estimates set relative weights.
  They are not calibrated probabilities. Slow vertical disagreement adjusts
  the less reliable eye. Looking steadily at an instrument never triggers
  automatic recentering.
* The wink classifier learns from one prompt cycle. During closure the tracker
  looks back for a stable point and holds it for up to 120 ms. If both eyes
  briefly disappear, settling can extend to 300 ms from onset. A prolonged
  wink uses relative movement of the open eye. Reopening limits abrupt jumps.
  The recovery signal lowers confidence and pauses slow drift updates while
  readings resemble the post-wink examples, for at most 25 seconds.
* A separate recovery check compares the current lid readings and vertical
  disagreement with the headset fit before a sustained wink. It requires
  at least 300 ms of open-eye history and 300 ms of one-eye closure. When
  one lid stays more closed and the pitch estimates diverge, the tracker
  reduces that eye's weight and adjusts its pitch by up to six degrees.
  It makes no horizontal offset correction. If both lids shift together
  the reference becomes unreliable and the adjustment backs off. The effect
  fades between 30 and 45 seconds after the last sustained wink. A stream
  gap over 200 ms clears the history.
* Each scored interval reports the unaligned per-eye errors and the median
  pitch adjustments in right, left order. Positive recovery preference
  favors the right eye, negative favors the left. The median right weight
  includes the ordinary error forecast and closure handling. Compare these
  with the combined result to distinguish alignment from a change in the
  underlying predictions.
* Only this diagnostic fit includes the shifted earlier pass at half weight.
  The ordinary training gates are unchanged. In `development.json`, each
  gaze holdout excludes one placement from both gaze and error training.
  The wink classifier has seen the third placement. The next two adaptive
  recordings informed the recovery and startup rules. Their side targets
  appeared later in the grid, so retrospective tests cannot establish
  accuracy on a fresh fit. Use a new session to validate the complete sequence.
* The report compares angular estimates before display rendering. It cannot
  establish gaze-to-photon latency, frame rate or multiplayer integrity.
  No score promotes a profile automatically.

## Short check across three headset placements

Run these checks separately with the headset seated normally. Remove it and
put it back on between runs. Follow the center of the ring with both eyes.
The first two runs take about 19 seconds each once tracking is ready. The
third takes about 63 seconds. Only the last run asks for winks. Hold each
pose until the cue changes, then watch the center dot with both eyes for
20 seconds after the prompts disappear. No game, stick or controller input
is involved.

Prepare the comparison **before** recording. Use a private directory for
each series. Set `history` to the development session and `frozen` to the
previously saved frozen JSON. This diagnostic can compare historical models
that would fail current training checks. It cannot activate them.

```sh
dest="$HOME/.local/share/dcs-linux/eye-tracking/calibration"
model="$(jq -r .EyeHome_EyeModel ~/.config/ProjectBabble/ApplicationData/LocalSettings.json)"
series="$(mktemp -d "$HOME/.local/state/dcs-linux/calibration/quick-XXXXXXXX")"
offload run --light --label 'DCS: freeze refit comparison' -- \
  env OPENBLAS_NUM_THREADS=1 "$dest/fit-env/bin/python" "$dest/quick.py" prepare \
  "$model" "$history" "$frozen" "$series/candidates.json"
dcs-gaze-session --check --series "$series" --placement 1
dcs-gaze-session --series "$series" --placement 1
```

Repeat the final command with placement 2, then 3, after each refit.
The launcher checks the source model, camera, scoring code, tracker, previous
recordings and comparison weights. Each pass runs the fast camera and both
optimized tracker modules in a private network namespace. It saves numeric
features and receipt times locally, including during wink onset and recovery.
No images are retained. The four extra channels are squint and widen for the
right eye, then the left eye. A single forward pass produces all 222 values.

Each private `quick-report.json` includes all completed placements. The first
center supplies the simulated offsets and never scores itself. Seven shuffled
off-center targets and two center returns measure error and drift. Check
rejected centers and missing targets before interpreting aggregate errors.
Reported corrections outside the live acceptance bounds are hypothetical.
The third report also checks how well lid, squint and widen predict the
second wink cycle and whether they misclassify downward gaze. Receipt times
cannot establish when focus appeared in the headset.

## Personalized wink and gaze training

Use `dcs-gaze-session --personalize --camera fast --passes 2` with DCS and
SteamVR closed and both Lighthouse stations green. Allow about three minutes
after tracking starts. Keep the headset seated the same way for both passes.

1. Follow the white dot with both eyes for 37 targets. Blink normally.
2. Keep the headset in place and follow the second grid. Winks wait until
   the final grid ends to avoid carrying wink-related drift into training.
3. Close the named eye and keep looking at the center dot. Open both when
   prompted. The four prompts repeat once, for eight cues in total. Hold each
   pose until the instruction changes. Training starts automatically.

This mode uses a temporary copy of the selected four-frame Baballonia model
with an additional 106 features per eye appended to its output. The isolated
tracker sends these features with their corresponding raw predictions. Only
the six predictions are forwarded to the usual tracker logic. The collector
saves settled grid features and raw cue scores in private `training.json`
files in the run directory. These are personal data. No camera images are
saved or sent off the machine. The training option and diagnostic flag are
mutually exclusive.

The Rust closure check estimates separate close and reopen thresholds in
model order. It uses the first prompt cycle and open-grid readings, then
checks individual frames of the second cycle, including the opposite wink.
Each pass writes `report.json`. Only the final pass checks winks and
only a successful check writes `lid-candidate.json`. Check the channel
mapping and consistency across sessions before testing a profile. A private tracker trial can use
`BABALLONIA_DCS_WINK_GUARD=1` with `BABALLONIA_DCS_LID_FILE` set to the
absolute path of the accepted profile. With the file unset the guard uses
its original fixed thresholds.

Training rejects recordings with more than 2° of raw center movement in
either eye. This also applies to training across multiple placements.
The local trainer fits separate final gaze weights and biases for each eye.
It keeps the convolutional features and eyelid outputs unchanged. Ridge
regression fits the change from the existing logits, giving each of the first
25 targets equal weight. It evaluates 12 held-out targets, then all 37 of the
second pass when requested. The second pass never contributes gaze training
data. The trainer checks each eye and the combined estimate, center movement,
and within-target scatter. `gaze-report.json` records these checks in degrees.
Only passing runs produce `gaze-candidate.onnx`. The two candidate types are
independent and neither activates automatically. Verify a new model in an
isolated tracker without stacking a previous gaze correction on top.

The optional `legacy` command uses a chronological split of an old
`gaze.bin` recording, leaving three frames between sets. The original
model may already have used the entire recording. Its output is for
offline checks only.

## Checking a different headset fit

To train for ordinary changes in how the headset sits, use two or more prior
personalization passes with the same camera and source model. When collecting
separate sessions, remove the headset between sessions and put it back on
normally. Avoid deliberately pushing the headset out of position. Reserve
another independent session for the final check.

The offline trainer gives each training location equal weight and penalizes
changes across recordings, within a fixation and on returns to center. It also
replays the local historical recording with the model inputs shifted by two
and four pixels along either axis. Each shift applies to both eyes and all
four time steps. This simulates movement in the camera crop. There is no
known conversion from these pixels to physical headset movement.

The first 75% of historical windows supply the shift penalty. The last 25%
after a three-window gap supply the paired sensitivity check. Each subset
uses disjoint temporal inputs. The ten off-center check locations per recorded
pass stay out of fitting. The two center returns contribute to training in
this mode, so the replay metrics are for development only.

Set `history` to a prior two-pass session directory, or supply several paths
after `--history`. Run from the repository root on Specdesk after installing
the trainer below. The archive and frozen weights remain private.

```sh
dest="$HOME/.local/share/dcs-linux/eye-tracking/calibration"
model="$(jq -r .EyeHome_EyeModel ~/.config/ProjectBabble/ApplicationData/LocalSettings.json)"
out="$(mktemp -d "$HOME/.local/state/dcs-linux/calibration/refit-XXXXXXXX")"
offload run --light --label 'DCS: train across headset placements' -- \
  env OPENBLAS_NUM_THREADS=1 "$dest/fit-env/bin/python" "$dest/reseat.py" \
  "$model" "$out" --history "$history" --capture "$HOME/.config/ProjectBabble/ModelData/gaze.bin"
dcs-gaze-session --check --verify-fit "$out/frozen.json"
```

After putting the headset back on, run
`dcs-gaze-session --camera fast --verify-fit "$out/frozen.json"`.
Allow about 90 seconds. Follow the same 37 targets and eight prompts as
in personalization. This runs the original model and scores the frozen gaze
weights on its features. All 37 targets count toward validation. No alignment
or retraining uses this pass. Only a passing check writes a candidate ONNX
model. No model or wink profile activates automatically. Wink checks still
run separately and the frozen gaze weights do not change eyelid scores.

## Original geometric check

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

For personalization, install the local trainer alongside the adapter and
run its offline tests with a compatible personal ONNX model. Use the
project's offload queue for builds, tests and offline training. The session
launcher already queues itself.

```sh
dest="$HOME/.local/share/dcs-linux/eye-tracking/calibration"
uv venv --python 3.12 "$dest/fit-env"
uv pip install --python "$dest/fit-env/bin/python" numpy==2.6.0 onnx==1.24.0 onnxruntime==1.32.0 pillow==13.0.0
install -m644 gaze-calibration/{legacy_data,train_gaze,stability,reseat,quick,adaptive,adaptive_fit,wink_fit}.py "$dest/"
dcs-gaze-session --check --personalize
export DCS_TEST_MODEL="$(jq -r .EyeHome_EyeModel ~/.config/ProjectBabble/ApplicationData/LocalSettings.json)"
(cd gaze-calibration && "$dest/fit-env/bin/python" -m unittest discover)
```

For the short refit and optional optimized flight, also build the fast
modules from the unpatched September source checkout. The script uses a
temporary source archive, the local NuGet cache and the installed runtime
for its parity tests. It leaves the normal Baballonia installation alone.

```sh
offload run --light --label 'DCS: build test tracker' -- \
  gaze-calibration/build-tracker "$BABALLONIA" "$dest/fast"
install -m755 gaze-calibration/dcs-gaze-recenter dcs-panel-test dcs-vr-record "$HOME/.local/bin/"
```

The [cockpit comparison](../VR_PERFORMANCE.md#temporary-panel-comparison)
uses the existing local DCS quality helper, launcher and recorder.
