#!/bin/bash
# Run on patched sources with a Linux Baballonia runtime. No camera or network access.
set -euo pipefail
src=${1:?Pass the patched Baballonia source directory}/src
runtime=$(realpath "${2:?Pass the Baballonia desktop runtime directory}")
tmp=$(mktemp -d)
trap 'rm -rf -- "${tmp:?}"' EXIT
cp "$src/Baballonia.IPCameraCapture/IPCameraCapture.cs" "$tmp/"
cp "$src/Baballonia/Contracts/"{IImageConverter,IImageTransformer,IVideoSource}.cs "$tmp/"
cp "$src/Baballonia/Services/ParameterSenderService.cs" "$tmp/"
cp "$src/Baballonia/Services/Inference/"{VideoSources/SingleCameraSource,Converters/MatToFloatMatConverter,Transformers/{ImageTransformer,DualImageTransformer},ImageCollector,Models/CameraSettings,Enums/{ColorType,Camera}}.cs "$tmp/"
cd "$tmp"
for dll in Avalonia.Base Baballonia.SDK OpenCvSharp Microsoft.ML.OnnxRuntime Microsoft.Extensions.{Hosting,Logging}.Abstractions; do
    ln -s "$runtime/$dll.dll" .
done
export LD_LIBRARY_PATH="$runtime${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
cat > Test.csproj <<'PROJECT'
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net10.0</TargetFramework>
    <Nullable>enable</Nullable>
    <ImplicitUsings>enable</ImplicitUsings>
  </PropertyGroup>
  <ItemGroup><Reference Include="*.dll" /></ItemGroup>
</Project>
PROJECT
cat > Endpoints.cs <<'CS'
// Stand-ins let us suspend the first socket write deterministically.
namespace OscCore
{
    public record OscMessage(string Path, params float[] Values);
}
namespace Baballonia.Contracts
{
    public class ICalibrationService
    {
        public (float Lower, float Upper, float Min, float Max) GetExpressionSettings(string key) =>
            (0, 1, 0, 1);
    }
    public class ILocalSettingsService
    {
        public TaskCompletionSource Initialized = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public T ReadSetting<T>(string key)
        {
            if (key == "AppSettings_UseDFR") Initialized.TrySetResult();
            object value = typeof(T) == typeof(bool) ? key == "AppSettings_UseDFR" : "";
            return (T)value;
        }
    }
}
namespace Baballonia.Helpers
{
    static class Mapping
    {
        public static float Remap(this float x, float low, float high, float min, float max) => x;
    }
}
namespace Baballonia.Services
{
    public class ProcessingLoopService
    {
        public record struct Expressions(float[]? FaceExpression, float[]? EyeExpression);
        public event Action<Expressions>? ExpressionChangeEvent;
        public void Emit(float x) => ExpressionChangeEvent?.Invoke(new(null, [x, 0, 0, x, 0, 0]));
    }
    public class VrcftModuleSendService
    {
        public Task<bool> Send(OscCore.OscMessage[] batch, CancellationToken ct) => Task.FromResult(true);
    }
    public class DfrSendService
    {
        public TaskCompletionSource Started = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public TaskCompletionSource Resume = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public TaskCompletionSource Finished = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public List<OscCore.OscMessage> Packets = new();
        public async Task<bool> Send(OscCore.OscMessage[] batch, CancellationToken ct)
        {
            Packets.AddRange(batch);
            Started.TrySetResult();
            await Resume.Task.WaitAsync(ct);
            if (Packets.Count >= 6) Finished.TrySetResult();
            return true;
        }
    }
}
CS
cat > Program.cs <<'CS'
using System.Reflection;
using Baballonia.Contracts;
using Baballonia.IPCameraCapture;
using Baballonia.Services;
using Baballonia.Services.Inference;
using Baballonia.Services.Inference.Enums;
using Baballonia.Services.Inference.VideoSources;
using Microsoft.Extensions.Logging.Abstractions;
using Microsoft.ML.OnnxRuntime.Tensors;
using OpenCvSharp;

static void Check(bool ok, string name)
{
    if (!ok) throw new Exception("Tracker regression in " + name);
}

using var cam = new IpCameraCapture("unused", NullLogger<IpCameraCapture>.Instance);
var parse = typeof(IpCameraCapture).GetMethod("ParseStreamBuffer", BindingFlags.NonPublic | BindingFlags.Instance)!;
object[] state = [new byte[8192], 0, 0, Array.Empty<byte>(), false, (byte)0, (byte)0];
void Feed(byte[] bytes)
{
    state[2] = bytes.Length;
    state[3] = bytes;
    parse.Invoke(cam, state);
}
using var jpeg = new Mat(48, 80, MatType.CV_8UC1);
Cv2.Randu(jpeg, 0, 255);
var large = jpeg.ImEncode(".jpg");
jpeg.SetTo(Scalar.All(77));
var small = jpeg.ImEncode(".jpg");
Check(small.Length < large.Length, "fixture");
Feed(large);
Feed(small[..1]);
Feed(small[1..^1]);
Feed(small[^1..]);
using var decoded = cam.AcquireRawMat()!;
using var reference = Mat.FromImageData(small);
Check(Cv2.Norm(decoded, reference, NormTypes.INF) == 0, "short JPEG after long, split delimiters");
Feed([0xff, 0xd8, ..new byte[9000], ..large]);
using var after = cam.AcquireRawMat()!;
using var expected = Mat.FromImageData(large);
Check(Cv2.Norm(after, expected, NormTypes.INF) == 0, "oversize recovery");

using var feed = new SyntheticCapture();
using var source = new SingleCameraSource(NullLogger.Instance, feed, "unused");
var bgr = expected.Clone();
feed.Publish(bgr);
using var gray = source.GetFrame(ColorType.Gray8)!;
Check(bgr.IsDisposed && gray.Channels() == 1, "converted source ownership");
var original = gray.Clone();
feed.Publish(original);
using var same = source.GetFrame(ColorType.Gray8)!;
Check(ReferenceEquals(original, same) && !same.IsDisposed, "unchanged source ownership");

var dual = new DualImageTransformer();
dual.LeftTransformer.TargetSize = dual.RightTransformer.TargetSize = new Size(128, 128);
using var collector = new ImageCollector();
var converter = new MatToFloatTensorConverter();
var tensor = new DenseTensor<float>([1, 8, 128, 128]);
var history = new List<Mat>();
for (int frame = 0; frame < 12; frame++)
{
    using var image = new Mat(128, 256, MatType.CV_8UC1);
    Cv2.Randu(image, 0, 255);
    using var pair = dual.Apply(image)!;
    var channels = pair.Split();
    foreach (var channel in channels)
    {
        Cv2.EqualizeHist(channel, channel);
        history.Insert(0, channel);
    }
    using var stack = collector.Apply(pair);
    if (frame < 4) { Check(stack == null, "collector warmup"); continue; }
    using var old = new Mat();
    Cv2.Merge(history.Take(8).ToArray(), old);
    Check(Cv2.Norm(stack!, old, NormTypes.INF) == 0, "temporal and eye ordering");
    converter.Convert(stack!, tensor);
    using var normalized = new Mat();
    old.ConvertTo(normalized, MatType.CV_32FC(8), 1f / 255f);
    using var flat = normalized.Reshape(1);
    var values = flat.AsSpan<float>();
    for (int c = 0; c < 8; c++)
        for (int p = 0; p < 128 * 128; p++)
            Check(tensor.Buffer.Span[c * 128 * 128 + p] == values[8 * p + c], "NCHW parity");
    long before = GC.GetAllocatedBytesForCurrentThread();
    converter.Convert(stack!, tensor);
    Check(GC.GetAllocatedBytesForCurrentThread() - before < 8192, "large tensor allocation");
}
foreach (var channel in history) channel.Dispose();
using var roi = new Mat(gray, new Rect(1, 1, 6, 3));
var resized = new DenseTensor<float>([1, 1, 2, 4]);
converter.Convert(roi, resized);
using var floats = new Mat();
roi.ConvertTo(floats, MatType.CV_32FC1, 1f / 255f);
Cv2.Resize(floats, floats, new Size(4, 2));
Check(floats.AsSpan<float>().SequenceEqual(resized.Buffer.Span), "strided resize");
converter.Convert(floats, resized);
Check(floats.AsSpan<float>().SequenceEqual(resized.Buffer.Span), "borrowed float input");

var pipeline = new ProcessingLoopService();
var dfr = new DfrSendService();
var settings = new ILocalSettingsService();
Environment.SetEnvironmentVariable("BABALLONIA_GAZE_STATUS_FILE", null);
using var sender = new ParameterSenderService(new(), dfr, settings, new(), pipeline,
    NullLogger<ParameterSenderService>.Instance);
using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
await sender.StartAsync(deadline.Token);
await settings.Initialized.Task.WaitAsync(deadline.Token);
pipeline.Emit(0.25f);
await dfr.Started.Task.WaitAsync(deadline.Token);
pipeline.Emit(0.5f);
pipeline.Emit(0.75f);
dfr.Resume.SetResult();
await dfr.Finished.Task.WaitAsync(deadline.Token);
await sender.StopAsync(deadline.Token);
Check(dfr.Packets.Count == 6, "lost or repeated gaze updates");
for (int i = 0; i < 3; i++)
{
    Check(dfr.Packets[i*2].Path.EndsWith("/EyesClosedAmount"), "lid order");
    var gaze = dfr.Packets[i*2 + 1];
    Check(gaze.Path.EndsWith("/LeftRightPitchYaw") && gaze.Values[1] == (i+1)*11.25f, "gaze order");
}
Console.WriteLine("JPEG, Mat ownership, temporal stack, tensor parity, allocation and OSC tests passed.");

class SyntheticCapture() : Baballonia.SDK.Capture("unused", NullLogger.Instance)
{
    public void Publish(Mat mat) { SetRawMat(mat); IsReady = true; }
    public override Task<bool> StartCapture() => Task.FromResult(true);
    public override Task<bool> StopCapture() => Task.FromResult(true);
}
CS
dotnet run -c Release -p:NuGetAudit=false --disable-build-servers
