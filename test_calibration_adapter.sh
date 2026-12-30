#!/bin/bash
# Run on a copy of Baballonia after applying both DCS eye patches.
set -euo pipefail
src=${1:?Pass the patched Baballonia source directory}
tmp=$(mktemp -d)
trap 'rm -rf -- "${tmp:?}"' EXIT
inference="$src/src/Baballonia/Services/Inference"
cp "$inference"/{DcsCalibration,DcsRecenter,WinkGuard}.cs "$tmp/"
# The guard needs the calibrated visible eye before it copies that channel.
awk '
    /_calibration.Process\(inferenceResult\)/ { calibration = NR }
    /_winkGuard.Prepare\(inferenceResult\)/ { guard = NR }
    /Filter.Filter\(inferenceResult\)/ { filter = NR }
    /_winkGuard.AfterFilter\(inferenceResult\)/ { after = NR }
    END { exit !(calibration && calibration < guard && guard < filter && filter < after) }
' "$inference/EyeProcessingPipeline.cs"
cd "$tmp"
cat > Test.csproj <<'PROJECT'
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net10.0</TargetFramework>
    <Nullable>enable</Nullable>
  </PropertyGroup>
</Project>
PROJECT
cat > Program.cs <<'CS'
using System;
using System.Buffers.Binary;
using System.IO;
using System.Net;
using System.Net.Sockets;
using Baballonia.Services.Inference;

static void Check(bool ok, string name)
{
    if (!ok) throw new Exception("Calibration regression in " + name);
}
static bool Near(float raw, double degrees) => Math.Abs((raw - 0.5) * 90 - degrees) < 0.0001;
const string stream = "BABALLONIA_DCS_CALIBRATION_STREAM";
const string file = "BABALLONIA_DCS_CALIBRATION_FILE";
Environment.SetEnvironmentVariable("DCS_GAZE_TRAINING", null);
Environment.SetEnvironmentVariable("DCS_GAZE_RESEAT", null);
Environment.SetEnvironmentVariable("BABALLONIA_DCS_RECENTER", null);
Environment.SetEnvironmentVariable(stream, null);
Environment.SetEnvironmentVariable(file, null);
Check(DcsCalibration.FromEnvironment() == null, "opt-in");

const string profile = """
{"version":1,"eyes":[{"x":[2,1.1,-0.2],"y":[1,0.1,0.9]},{"x":[-1,0.7,0.2],"y":[-4,-0.1,1.2]}]}
""";
const string curved = """
{"version":2,"eyes":[{"x":[0,1,0,2,-3,1],"y":[0,0,1,-1,2,4]},{"x":[0,1,0,-6,1,1],"y":[0,0,1,3,-2,-2]}]}
""";
Environment.SetEnvironmentVariable(file, "test.json");
foreach (var bad in new[] {
    null, "!!", "null", "{}", """{"version":1,"eyes":[null,null]}""",
    profile.Replace("1.1", "1.351"), profile.Replace("0.9", "0.649"),
    profile.Replace("-0.2", "-0.31"), profile.Replace("-4", "8.1"),
    profile.Replace("1.1", "1e500"), profile.Replace("1.1", "null"),
    profile.Replace("[2,1.1,-0.2]", "null"), profile.Replace("2,1.1", "1.1"),
    profile.Replace("\"eyes\"", "\"extra\":0,\"eyes\""),
    profile.Replace("\"version\":1", "\"version\":1,\"version\":1"),
    profile.Replace("\"version\":1", "\"version\":2"),
    curved.Replace("\"version\":2", "\"version\":1"),
    curved.Replace("\"version\":2", "\"version\":3"),
    curved.Replace("-6,1,1", "-6.01,0,0"), curved.Replace("-6,1,1", "-6,1,1.01"),
    curved.Replace("-6,1,1", "-6,1"), curved.Replace("-6,1,1", "1e500,0,0"),
    curved.Replace("-6,1,1", "1,1,1,1"), curved.Replace("1,3,-2,-2", "0.64,3,-2,-2") })
{
    if (bad != null) File.WriteAllText("test.json", bad);
    try { DcsCalibration.FromEnvironment()?.Dispose(); }
    catch (InvalidDataException) { continue; }
    throw new Exception("Invalid or missing calibration accepted.");
}

using var rx = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
rx.Bind(new IPEndPoint(IPAddress.Loopback, 19021));
rx.ReceiveTimeout = 1000;
File.WriteAllText("test.json", profile);
using (var mapped = DcsCalibration.FromEnvironment()!)
{
    float[] extreme = [1, 1.25f, 0, 1, -0.25f, 1];
    Check(mapped.Process(extreme) && extreme[1] == 1 && extreme[3] == 1, "clamping");
    Check(rx.Available == 0, "stream disabled");
}
Environment.SetEnvironmentVariable(stream, "1");
float[] original = [0.4f, 0.7f, -0.04f, 0.8f, 0.4f, 1.05f];
using var calibration = DcsCalibration.FromEnvironment()!;
Check(!calibration.Process([0, 0, 0, 0, 0]), "short input");
foreach (float bad in new[] { float.NaN, float.PositiveInfinity, 1.26f, -0.26f })
    Check(!calibration.Process([0, 0, 0, 0, 0, bad]), "invalid channel");
var values = (float[])original.Clone();
Check(calibration.Process(values), "process");
Check(Near(values[0], -5.3) && Near(values[1], 23.6) &&
      Near(values[3], 29.3) && Near(values[4], -1.9), "affine map and slot ordering");
Check(values[2] == original[2] && values[5] == original[5], "unmodified lids");
Span<byte> packet = stackalloc byte[64];
Check(rx.Receive(packet) == 24, "datagram size");
for (int i = 0; i < 6; i++)
    Check(BinaryPrimitives.ReadSingleLittleEndian(packet[(i * 4)..]) == original[i], "raw stream");
Check(rx.Available == 0, "invalid samples not emitted");
File.WriteAllText("test.json", curved);
using (var nonlinear = DcsCalibration.FromEnvironment()!)
{
    static float Raw(double angle) => (float)(0.5 + angle / 90);
    float[] sample = [Raw(-5), Raw(10), 0.1f, Raw(25), Raw(-30), 0.2f];
    foreach (int shut in new[] { 0, 3 })
    {
        values = (float[])sample.Clone();
        values[shut + 2] = 0.9f;
        var raw = (float[])values.Clone();
        Check(nonlinear.Process(values), "nonlinear map");
        Check(Near(values[0], -5.25) && Near(values[1], 10.9375), "quadratic basis");
        Check(Near(values[3], 28) && Near(values[4], -36), "bounded curvature with linear motion");
        Check(rx.Receive(packet) == 24, "v2 packet");
        for (int i = 0; i < 6; i++)
            Check(BinaryPrimitives.ReadSingleLittleEndian(packet[(i * 4)..]) == raw[i], "v2 raw stream");
        var guard = new WinkGuard();
        Check(guard.Prepare(values), "wink after correction");
        for (int i = 0; i < 2; i++)
            Check(values[i] == values[i + 3], "visible channel copied");
        Check(Near(values[1], shut == 0 ? -36 : 10.9375), "visible channel calibration");
        Check(values[2] == raw[2] && values[5] == raw[5], "v2 lids");
    }
    float[] extreme = [-0.25f, 1.25f, 0, 1.25f, -0.25f, 0];
    Check(nonlinear.Process(extreme) && extreme[0] == 0 && extreme[1] == 1 &&
          extreme[3] == 1 && extreme[4] == 0, "v2 final clipping");
    Check(rx.Receive(packet) == 24, "v2 extreme packet");
}
Environment.SetEnvironmentVariable(file, null);
using var streamOnly = DcsCalibration.FromEnvironment()!;
values = (float[])original.Clone();
Check(streamOnly.Process(values) && original.AsSpan().SequenceEqual(values), "stream only");
Check(rx.Receive(packet) == 24, "stream without a profile");
float[] features = new float[218];
original.CopyTo(features, 0);
features[217] = 5.5f;
Check(!streamOnly.Process(features), "feature stream requires training mode");
Environment.SetEnvironmentVariable("DCS_GAZE_TRAINING", "1");
using var training = DcsCalibration.FromEnvironment()!;
Check(training.Training && !training.Process(original), "training packet length");
Check(training.Process(features), "feature stream");
byte[] capture = new byte[873];
Check(rx.Receive(capture) == 872 && BinaryPrimitives.ReadSingleLittleEndian(capture.AsSpan(868)) == 5.5f,
      "features and labels share a single datagram");
features[217] = float.NaN;
Check(!training.Process(features), "nonfinite features");
Environment.SetEnvironmentVariable("DCS_GAZE_RESEAT", "1");
using var quick = DcsCalibration.FromEnvironment()!;
float[] full = new float[222];
original.CopyTo(full, 0);
full[221] = .36f;
Check(!quick.Process(new float[218]) && quick.Process(full), "quick packet width");
byte[] datagram = new byte[889];
Check(rx.Receive(datagram) == 888 && BinaryPrimitives.ReadSingleLittleEndian(datagram.AsSpan(884)) == .36f,
      "extra expression channel");
full[221] = float.NaN;
Check(!quick.Process(full), "invalid expression");
using var center = new DcsRecenter();
static float[] Fixation() => [0.55f, 0.46f, .05f, .45f, .57f, .06f];
center.Begin(0);
for (int i=0; i<2000; i+=20) Check(center.Update(Fixation(), i) == null, "early recenter");
var corrected = Fixation();
Check(center.Update(corrected, 2000) == true, "accepted fixation");
foreach (int j in new[]{0,1,3,4}) Check(Near(corrected[j], 0), "per-eye offset");
Check(corrected[2] == .05f && corrected[5] == .06f, "unchanged closures");
foreach (string fault in new[]{"drift","blink","offset","gap"})
{
    center.Begin(0);
    for (int i=0; i<2000; i+=20)
    {
        if (fault == "gap") break;
        var f = Fixation();
        if (fault == "offset") f[1] = .61f;
        if (fault == "blink") f[2] = .7f;
        if (fault == "drift" && i>1000) f[0] = .45f;
        center.Update(f,i);
    }
    corrected = Fixation();
    Check(center.Update(corrected,2000)==false && Near(corrected[1],0), "retained offset after "+fault);
}
Environment.SetEnvironmentVariable("BABALLONIA_DCS_RECENTER", "center.sock");
try { DcsCalibration.FromEnvironment(); throw new Exception("live recenter during capture"); }
catch (InvalidDataException) { }
Environment.SetEnvironmentVariable(stream, null);
using var live = DcsCalibration.FromEnvironment()!;
using var peer = new Socket(AddressFamily.Unix, SocketType.Dgram, ProtocolType.Unspecified);
peer.Bind(new UnixDomainSocketEndPoint("reply.sock"));
peer.ReceiveTimeout = 1000;
for (int i=0;i<2;i++)
{
    peer.SendTo("center"u8, new UnixDomainSocketEndPoint("center.sock"));
    Check(live.Process(Fixation()), "trigger");
}
Check(peer.Receive(packet)==4 && packet[..4].SequenceEqual("busy"u8), "busy while collecting");
Console.WriteLine("Passed schema, affine and quadratic correction, winks, raw loopback, invalid input and opt-in checks.");
CS
dotnet run -c Release --property:NuGetAudit=false --disable-build-servers
