<#
.SYNOPSIS
  Builds the distributable Windows zip of the desktop app.

.DESCRIPTION
  Publishes the WinUI app self-contained (.NET runtime and Windows App SDK runtime
  bundled, so nothing needs to be installed), with the public brand name, then zips it
  with a README, third-party license list and SHA-256 checksum.

  Output: dist\<Brand>-<Version>-win-x64.zip (+ .sha256), symbols in dist\symbols\.

.EXAMPLE
  pwsh scripts\package-release.ps1
#>
[CmdletBinding()]
param(
    # Public releases must use "Dudufiles" (PLAN.md naming rule).
    [string]$BrandName = 'Dudufiles',
    # Defaults to [workspace.package] version in Cargo.toml.
    [string]$Version
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot

if (-not $Version) {
    $m = Select-String -Path (Join-Path $repo 'Cargo.toml') -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $m) { throw 'Could not read version from Cargo.toml' }
    $Version = $m.Matches[0].Groups[1].Value
}

# The in-app update notice reads whatsnew.txt from the published release: it must
# describe the version being packaged (attach it to the GitHub release as an asset).
$whatsNewFile = Join-Path $repo 'whatsnew.txt'
$whatsNewHead = Get-Content $whatsNewFile -TotalCount 1
if ($whatsNewHead -notmatch "^\s*version:\s*$([regex]::Escape($Version))\s*$") {
    throw "whatsnew.txt must start with 'version: $Version' (found '$whatsNewHead')"
}

$name = "$BrandName-$Version-win-x64"
$dist = Join-Path $repo 'dist'
$stage = Join-Path $dist $name
$symbols = Join-Path $dist "symbols\$name"
$zip = Join-Path $dist "$name.zip"

Write-Host "Packaging $name"
foreach ($p in @($stage, $symbols, $zip, "$zip.sha256")) {
    if (Test-Path $p) { Remove-Item -Recurse -Force $p }
}
New-Item -ItemType Directory -Force $stage, $symbols | Out-Null

# 1. Publish (the Interop project runs `cargo build -p dindu-ffi --release` itself).
#    Self-contained publishes are IL-trimmed (Dindufiles.App.csproj).
$proj = Join-Path $repo 'app-windows\Dindufiles.App\Dindufiles.App.csproj'
dotnet publish $proj -c Release -r win-x64 -p:Platform=x64 `
    -p:SelfContained=true -p:WindowsAppSDKSelfContained=true `
    -p:BrandName=$BrandName -p:Version=$Version `
    -o $stage --nologo 2>&1 | Tee-Object -Variable publishLog
if ($LASTEXITCODE -ne 0) { throw "dotnet publish failed ($LASTEXITCODE)" }

# Trimming may remove code that is only reached through reflection. The Microsoft
# WinRT projection assemblies have known warnings (reviewed and accepted, see PLAN.md);
# any other trim warning, in particular one in this repository's code, fails the release.
$knownTrimWarnings = "Assembly '(WinRT\.Runtime|Microsoft\.Windows\.SDK\.NET)' produced trim warnings"
$trimWarnings = $publishLog | ForEach-Object { "$_" } |
    Where-Object { $_ -match 'warning IL\d{4}' -and $_ -notmatch $knownTrimWarnings } | Sort-Object -Unique
if ($trimWarnings) { throw "Unreviewed trim warnings:`n$($trimWarnings -join "`n")" }

$exe = Join-Path $stage "$BrandName.exe"
if (-not (Test-Path $exe)) { throw "expected $exe was not produced" }
if (-not (Test-Path (Join-Path $stage 'dindu_ffi.dll'))) { throw 'dindu_ffi.dll missing from publish output' }

# 2. Keep debug symbols out of the user package.
Get-ChildItem $stage -Recurse -Filter *.pdb | Move-Item -Destination $symbols -Force

# 3. README and third-party license list.
$readme = @"
$BrandName $Version (Windows x64)
==============================

Direct, encrypted file transfers between PCs.

Requirements
  - Windows 10 version 2004 (build 19041) or later, x64. Windows 11 recommended.
  - Nothing to install: the .NET and Windows App SDK runtimes are included.

Getting started
  1. Extract the whole folder (do not run it from inside the zip).
  2. Run $BrandName.exe.
  3. Sending: add files or folders, click "Create invitation", and give the
     invitation text to the recipient over a channel you trust.
     Windows Firewall may ask to allow the app the first time: allow it on
     private networks so the recipient can connect.
  4. Receiving: paste the invitation, choose a folder, click Connect, review the
     offer, and click "Accept and save".

Good to know
  - This build is not code-signed yet, so Windows SmartScreen may warn on first
    run ("More info" > "Run anyway").
  - Connecting across the internet works through home routers: public relay
    servers (run by n0.computer) help the PCs find a direct path and forward
    the encrypted transfer if none exists. Relays never see your files. The app
    shows whether a transfer is direct or relayed; turn relays off with
    "Direct only" in the connection settings (top right).
  - Everything is end-to-end encrypted (QUIC, TLS 1.3). The sender's identity is
    verified, every chunk is integrity-checked, received files are marked as
    downloaded from the internet, are never opened automatically, and never
    replace existing files.
  - No accounts, no cloud, no telemetry.
  - Your device identity key is stored, encrypted with Windows DPAPI, in
    %APPDATA%\Dindufiles\identity.key. Deleting it gives this PC a new identity.

License: MIT (see LICENSE.txt).
Third-party software: see THIRD-PARTY-LICENSES.txt.
"@
Set-Content -Path (Join-Path $stage 'README.txt') -Value $readme -Encoding utf8
Copy-Item (Join-Path $repo 'LICENSE') (Join-Path $stage 'LICENSE.txt')

$meta = cargo metadata --format-version 1 --manifest-path (Join-Path $repo 'Cargo.toml') --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$own = @('dindu-core', 'dindu-ffi', 'dindu')
# Only crates actually linked into dindu_ffi.dll (normal dependencies, resolved graph).
$nodes = @{}
foreach ($n in $meta.resolve.nodes) { $nodes[$n.id] = $n }
$ffiId = ($meta.packages | Where-Object name -eq 'dindu-ffi').id
$seen = [System.Collections.Generic.HashSet[string]]::new()
$queue = [System.Collections.Generic.Queue[string]]::new()
$queue.Enqueue($ffiId)
while ($queue.Count) {
    $id = $queue.Dequeue()
    if (-not $seen.Add($id)) { continue }
    foreach ($d in $nodes[$id].deps) {
        if ($d.dep_kinds | Where-Object { $null -eq $_.kind -or $_.kind -eq 'normal' }) { $queue.Enqueue($d.pkg) }
    }
}
$rustLines = $meta.packages | Where-Object { $seen.Contains($_.id) -and $own -notcontains $_.name } |
    Sort-Object name, version |
    ForEach-Object { '{0} {1}  [{2}]  {3}' -f $_.name, $_.version, ($_.license ?? 'see repository'), ($_.repository ?? '') }

$assets = Join-Path $repo 'app-windows\Dindufiles.App\obj\project.assets.json'
$nuget = (Get-Content $assets -Raw | ConvertFrom-Json).libraries.PSObject.Properties |
    Where-Object { $_.Value.type -eq 'package' } | ForEach-Object { $_.Name.Replace('/', ' ') } | Sort-Object

$notice = @"
Third-party components included in $BrandName $Version
=====================================================

This list names each bundled component, its version and its declared license.
The full license texts are available from each project's repository.

.NET runtime and Windows App SDK (Microsoft) are redistributed under their
respective Microsoft licenses.

NuGet packages ($($nuget.Count)):
$($nuget -join "`n")

Rust crates linked into dindu_ffi.dll ($($rustLines.Count)):
$($rustLines -join "`n")
"@
Set-Content -Path (Join-Path $stage 'THIRD-PARTY-LICENSES.txt') -Value $notice -Encoding utf8

# 4. Zip and checksum.
Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -Path "$zip.sha256" -Value "$hash  $(Split-Path -Leaf $zip)" -Encoding ascii

$size = [math]::Round((Get-Item $zip).Length / 1MB, 1)
$files = (Get-ChildItem $stage -Recurse -File).Count
Write-Host "Created $zip ($size MB, $files files)"
Write-Host "SHA-256 $hash"
