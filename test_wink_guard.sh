#!/bin/bash
# Run against a Baballonia tree with baballonia-wink.patch applied.
set -euo pipefail
src=${1:?Pass the patched Baballonia source directory}
tmp=$(mktemp -d)
trap 'rm -rf -- "${tmp:?}"' EXIT
cp "$src/src/Baballonia/Services/Inference/WinkGuard.cs" "$tmp/"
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
using System.IO;
using Baballonia.Services.Inference;

static void Check(bool ok)
{
    if (!ok) throw new Exception("Wink guard regression");
}

const string file = "BABALLONIA_DCS_LID_FILE";
Environment.SetEnvironmentVariable(file, null);
var guard = new WinkGuard();
float[] open = [0.1f, 0.3f, 0.1f, 0.5f, 0.6f, 0.2f];
var original = (float[])open.Clone();
Check(guard.Prepare(open) && open.AsSpan().SequenceEqual(original));
Check(ReferenceEquals(guard.AfterFilter(open), open));
Check(!guard.Prepare([0, 0, 0, 0, 0]));
Check(!guard.Prepare([0, 0, 0, float.NaN, 0, 0]));
Check(!guard.Prepare([0, 0, 1, 0, 0, 1]));

foreach (int shut in new[] { 0, 3 })
{
    int visible = 3 - shut;
    var wink = (float[])original.Clone();
    wink[shut + 2] = 0.9f;
    Check(guard.Prepare(wink));
    Check(wink[shut + 2] == 0.9f && wink[visible + 2] == original[visible + 2]);
    // Filter histories can disagree even when current inputs match.
    var filtered = (float[])original.Clone();
    var result = guard.AfterFilter(filtered);
    Check(filtered.AsSpan().SequenceEqual(original));
    foreach (int i in new[] { 0, 1 })
    {
        Check(wink[shut + i] == original[visible + i]);
        Check(result[shut + i] == original[visible + i]);
        Check(result[visible + i] == original[visible + i]);
    }
    var partial = (float[])original.Clone();
    partial[shut + 2] = 0.5f;
    Check(guard.Prepare(partial) && partial[0] == partial[3]);
    Check(guard.Prepare(open) && open.AsSpan().SequenceEqual(original));
    var squint = (float[])original.Clone();
    squint[shut + 2] = 0.5f;
    Check(guard.Prepare(squint) && squint[0] != squint[3]);
}
const string profile = """
{"version":1,"left_channel":2,"close":[0.20,0.40],"reopen":[0.12,0.25]}
""";
Environment.SetEnvironmentVariable(file, "lids.json");
foreach (var bad in new[] {
    null, "!!", "null", "{}", profile.Replace("version\":1", "version\":2"),
    profile.Replace("left_channel\":2", "left_channel\":0"),
    profile.Replace("left_channel\":2", "left_channel\":3"),
    profile.Replace("left_channel\":2", "extra\":1"),
    profile.Replace("left_channel\":2", "left_channel\":1,\"left_channel\":2"),
    profile.Replace("[0.20,0.40]", "null"), profile.Replace("0.20,0.40", "0.20"),
    profile.Replace("0.25", "0.25,0.15"), profile.Replace("0.12", "0.079"),
    profile.Replace("0.40", "0.901"), profile.Replace("0.20", "0.149"),
    profile.Replace("0.40", "1e500"), profile.Replace("0.25", "-1e500"),
    profile + new string(' ', 16384) })
{
    if (bad != null) File.WriteAllText("lids.json", bad);
    try { _ = new WinkGuard(); }
    catch (InvalidDataException) { continue; }
    throw new Exception("Invalid or missing lid profile accepted.");
}
File.WriteAllText("lids.json", profile);
var personalized = new WinkGuard();
File.Delete("lids.json");
foreach (int shut in new[] { 0, 3 })
{
    int visible = 3 - shut;
    float close = shut == 0 ? 0.20f : 0.40f;
    float reopen = shut == 0 ? 0.12f : 0.25f;
    foreach (var (lid, closed) in new[] {
        (close - 0.001f, false), (close, true), (reopen + 0.001f, true), (reopen, false) })
    {
        var raw = (float[])original.Clone();
        raw[shut + 2] = lid;
        Check(personalized.Prepare(raw));
        Check(raw[shut + 2] == lid && raw[visible + 2] == original[visible + 2]);
        var filtered = personalized.AfterFilter(original);
        for (int k = 0; k < 2; k++)
        {
            float expected = original[(closed ? visible : shut) + k];
            Check(raw[shut + k] == expected && filtered[shut + k] == expected);
            Check(raw[visible + k] == original[visible + k]);
        }
    }
}
Check(!personalized.Prepare([0, 0, 0.21f, 0, 0, 0.42f]));
Check(personalized.Prepare(open) && open.AsSpan().SequenceEqual(original));
File.WriteAllText("lids.json", """
{"version":1,"left_channel":1,"close":[0.11,0.90],"reopen":[0.08,0.87]}
""");
_ = new WinkGuard();
Console.WriteLine("Passed defaults, personalized thresholds, both winks, blink, hysteresis, filter state and invalid profiles.");
CS
dotnet run -c Release --property:NuGetAudit=false --disable-build-servers
