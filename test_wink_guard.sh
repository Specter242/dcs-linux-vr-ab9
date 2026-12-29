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
  </PropertyGroup>
</Project>
PROJECT
cat > Program.cs <<'CS'
using System;
using Baballonia.Services.Inference;

static void Check(bool ok)
{
    if (!ok) throw new Exception("Wink guard regression");
}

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
Console.WriteLine("Passed open, both winks, blink, hysteresis, filter history and invalid samples.");
CS
dotnet run -c Release --property:NuGetAudit=false --disable-build-servers
