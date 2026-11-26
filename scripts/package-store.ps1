<#
.SYNOPSIS
  Builds the Microsoft Store upload package (.msixupload) for the desktop app.

.DESCRIPTION
  Packages the WinUI app as MSIX with the Partner Center identity, brand
  "Dudufiles", .NET bundled (self-contained) and a framework dependency on the
  Windows App Runtime (the Store installs it automatically). The package is NOT
  signed: the Store signs it during certification.

  Get the identity values in Partner Center after reserving the app name:
  App > Product management > Product identity:
    Package/Identity/Name                 -> -IdentityName
    Package/Identity/Publisher            -> -Publisher
    Package/Properties/PublisherDisplayName -> -PublisherDisplayName

.EXAMPLE
  pwsh scripts\package-store.ps1 -IdentityName 12345Contoso.Dudufiles `
       -Publisher "CN=00000000-0000-0000-0000-000000000000" -PublisherDisplayName "teton-dev" -Version 1.0.0

.EXAMPLE
  # Local test build with placeholder identity (cannot be uploaded):
  pwsh scripts\package-store.ps1 -Placeholder -Version 1.0.0
#>
[CmdletBinding()]
param(
    [string]$IdentityName,
    [string]$Publisher,
    [string]$PublisherDisplayName,
    # Store rule: first part >= 1, fourth part must be 0. Three parts are padded with .0.
    [Parameter(Mandatory)][string]$Version,
    [string]$BrandName = 'Dudufiles',
    # Build with the placeholder identity from Package.appxmanifest (test only).
    [switch]$Placeholder
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$appDir = Join-Path $repo 'app-windows\Dindufiles.App'

# --- Validate version against Store rules.
$parts = $Version.Split('.')
if ($parts.Count -eq 3) { $parts += '0' }
if ($parts.Count -ne 4 -or ($parts | Where-Object { $_ -notmatch '^\d+$' -or [int]$_ -gt 65535 })) {
    throw "Version '$Version' must be major.minor.build (each 0-65535)."
}
if ([int]$parts[0] -lt 1) { throw "Store packages cannot have major version 0 (got $Version)." }
if ([int]$parts[3] -ne 0) { throw "The fourth version part is reserved for the Store and must be 0." }
$msixVersion = $parts -join '.'

# --- Identity.
if ($Placeholder) {
    if ($IdentityName -or $Publisher -or $PublisherDisplayName) { throw 'Use either -Placeholder or the identity parameters, not both.' }
    Write-Warning 'Placeholder identity: this package is for local inspection only and cannot be uploaded.'
} else {
    if (-not ($IdentityName -and $Publisher -and $PublisherDisplayName)) {
        throw 'Pass -IdentityName, -Publisher and -PublisherDisplayName from Partner Center (or -Placeholder for a test build).'
    }
    if ($Publisher -notmatch '^CN=') { throw "Publisher must be the full 'CN=...' value from Partner Center." }
}

$out = Join-Path $repo 'dist\store'
$work = Join-Path $repo 'obj\store'
foreach ($d in $out, $work) { if (Test-Path $d) { Remove-Item -Recurse -Force $d }; New-Item -ItemType Directory -Force $d | Out-Null }

# --- Manifest copy with identity, version and brand filled in.
[xml]$m = Get-Content (Join-Path $appDir 'Package.appxmanifest') -Raw
$m.Package.Identity.Version = $msixVersion
if (-not $Placeholder) {
    $m.Package.Identity.Name = $IdentityName
    $m.Package.Identity.Publisher = $Publisher
    $m.Package.Properties.PublisherDisplayName = $PublisherDisplayName
}
$m.Package.Properties.DisplayName = $BrandName
$m.Package.Applications.Application.VisualElements.DisplayName = $BrandName
$manifest = Join-Path $work 'Package.appxmanifest'
$m.Save($manifest)

# --- Build the MSIX upload package.
$proj = Join-Path $appDir 'Dindufiles.App.csproj'
$appVersion = ($parts[0..2] -join '.')
dotnet build $proj -c Release -p:Platform=x64 -r win-x64 `
    -p:WindowsPackageType=MSIX -p:GenerateAppxPackageOnBuild=true `
    -p:AppxPackageSigningEnabled=false -p:UapAppxPackageBuildMode=StoreUpload `
    -p:AppxBundle=Never -p:AppxPackageDir="$out\" -p:AppxSymbolPackageEnabled=false `
    -p:SelfContained=true -p:WindowsAppSDKSelfContained=false `
    -p:StoreManifest="$manifest" -p:BrandName=$BrandName -p:Version=$appVersion `
    --nologo
if ($LASTEXITCODE -ne 0) { throw "dotnet build failed ($LASTEXITCODE)" }

$upload = Get-ChildItem $out -Recurse -Filter *.msixupload | Select-Object -First 1
$msix = Get-ChildItem $out -Recurse -Filter *.msix | Select-Object -First 1
if (-not $upload) { throw "no .msixupload produced under $out" }
# Release artifacts carry the public brand (the build names them after the project).
$suffix = if ($Placeholder) { '_PLACEHOLDER' } else { '' }
$branded = Join-Path $out "$($BrandName)_$($msixVersion)_x64$suffix.msixupload"
Move-Item $upload.FullName $branded
$upload = Get-Item $branded
Write-Host "Store upload: $($upload.FullName) ($([math]::Round($upload.Length / 1MB, 1)) MB)"
if ($msix) { Write-Host "Inner package: $($msix.FullName)" }
