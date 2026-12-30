#!/bin/bash
# Run on a copy of Baballonia after applying both DCS eye patches.
set -euo pipefail
src=${1:?Pass the patched Baballonia source directory}
tmp=$(mktemp -d)
trap 'rm -rf -- "${tmp:?}"' EXIT
cp "$src/src/Baballonia/Services/Inference/DcsCalibration.cs" "$tmp/"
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
Environment.SetEnvironmentVariable(stream, null);
Environment.SetEnvironmentVariable(file, null);
Check(DcsCalibration.FromEnvironment() == null, "opt-in");

const string profile = """
{"version":1,"eyes":[{"x":[2,1.1,-0.2],"y":[1,0.1,0.9]},{"x":[-1,0.7,0.2],"y":[-4,-0.1,1.2]}]}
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
    profile.Replace("\"version\":1", "\"version\":2") })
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
Environment.SetEnvironmentVariable(file, null);
using var streamOnly = DcsCalibration.FromEnvironment()!;
values = (float[])original.Clone();
Check(streamOnly.Process(values) && original.AsSpan().SequenceEqual(values), "stream only");
Check(rx.Receive(packet) == 24, "stream without a profile");
Console.WriteLine("Passed schema, affine correction, raw loopback, invalid input and opt-in checks.");
CS
dotnet run -c Release --property:NuGetAudit=false --disable-build-servers
