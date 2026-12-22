<#
Builds DuoDeck.msix: the tray app, the engine and Node 24 as one full-trust package (docs/DESKTOP-DISTRIBUTION.md, "Windows").
Nothing here publishes or uploads anything.

  package.ps1 [-Version 1.0.0.0] [-IdentityName ...] [-Publisher "CN=..."] [-PublisherDisplayName ...]
              [-Out dist] [-Debug] [-TestSign]

The identity values must match the Microsoft Partner Center product identity for a Store upload (the Store then signs
the package itself). The defaults are placeholders for testing. -TestSign signs with a throwaway self-signed
certificate whose subject is -Publisher, only to prove the package signs and installs on a test machine.
#>
param(
  [string]$Version = "0.1.0.0",
  [string]$IdentityName = "DuoDeck.Placeholder",
  [string]$Publisher = "CN=DuoDeck Test",
  [string]$PublisherDisplayName = "DuoDeck",
  [string]$Out = "dist",
  [switch]$Debug,
  [switch]$TestSign
)
$ErrorActionPreference = "Stop"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..\..")   # the repository root
$NodeVersion = "24.24.0"
$NodeSha256 = "97cde0e6f2bfc44422cdb37ea507ca06f257b8bd70852ee532d44684e46561fc"   # node-v24.24.0-win-x64.zip, from nodejs.org SHASUMS256.txt
$Profile = if ($Debug) { "debug" } else { "release" }
if ($Version -notmatch '^\d+\.\d+\.\d+\.\d+$') { throw "-Version must have four parts, like 1.0.0.0" }
if (-not [IO.Path]::IsPathRooted($Out)) { $Out = Join-Path (Get-Location) $Out }
New-Item -ItemType Directory -Force $Out | Out-Null

function Find-SdkTool([string]$name) {
  $hit = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Recurse -Filter $name -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending | Select-Object -First 1
  if (-not $hit) { throw "$name not found: install the Windows 10/11 SDK" }
  $hit.FullName
}

# --- programs: the engine reports the release number (engine.info engineVersion), not Cargo's 0.1.0 ---
$short = ($Version -split '\.')[0..2] -join '.'
$env:DUODECK_VERSION = $short
$flags = @("--locked"); if (-not $Debug) { $flags += "--release" }
Push-Location (Join-Path $Root "engine"); cargo build @flags; if ($LASTEXITCODE) { throw "engine build failed" }; Pop-Location
Push-Location (Join-Path $Root "windows"); cargo build @flags; if ($LASTEXITCODE) { throw "tray build failed" }; Pop-Location
$engine = Join-Path $Root "engine\target\$Profile\duodeck-engine.exe"
$tray = Join-Path $Root "windows\target\$Profile\duodeck-tray.exe"

# --- Node, pinned and checked ---
$cache = Join-Path $Root "windows\target\pkg-cache"; New-Item -ItemType Directory -Force $cache | Out-Null
$zip = Join-Path $cache "node-v$NodeVersion-win-x64.zip"
if (-not (Test-Path $zip)) { Invoke-WebRequest "https://nodejs.org/dist/v$NodeVersion/node-v$NodeVersion-win-x64.zip" -OutFile $zip }
if ((Get-FileHash $zip -Algorithm SHA256).Hash.ToLower() -ne $NodeSha256) { Remove-Item $zip; throw "checksum mismatch: $zip" }
$nodeDir = Join-Path $cache "node-$NodeVersion"
if (-not (Test-Path (Join-Path $nodeDir "node.exe"))) {
  Remove-Item -Recurse -Force $nodeDir -ErrorAction SilentlyContinue
  Expand-Archive $zip -DestinationPath $cache -Force
  Rename-Item (Join-Path $cache "node-v$NodeVersion-win-x64") $nodeDir
}

# --- layout ---
$stage = Join-Path $Out "stage"; Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
$app = Join-Path $stage "DuoDeck"; $assets = Join-Path $stage "Assets"
New-Item -ItemType Directory -Force $app, $assets | Out-Null
Copy-Item -Path $engine, $tray, (Join-Path $nodeDir "node.exe") -Destination $app
Copy-Item (Join-Path $Root "LICENSE"), (Join-Path $Root "NOTICE") $app

# Tiles and the Store logo, drawn from the 1024 px app icon.
Add-Type -AssemblyName System.Drawing
$icon = [Drawing.Image]::FromFile((Join-Path $Root "engine\desktop\package\AppIcon.png"))
foreach ($tile in @{ "Square44x44Logo" = 44; "Square150x150Logo" = 150; "StoreLogo" = 50 }.GetEnumerator()) {
  $size = $tile.Value
  $bmp = New-Object Drawing.Bitmap $size, $size
  $g = [Drawing.Graphics]::FromImage($bmp)
  $g.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
  $g.DrawImage($icon, 0, 0, $size, $size); $g.Dispose()
  $bmp.Save((Join-Path $assets "$($tile.Key).png"), [Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
}
$icon.Dispose()

$manifest = Get-Content (Join-Path $PSScriptRoot "AppxManifest.xml") -Raw
foreach ($pair in @{ IDENTITY_NAME = $IdentityName; PUBLISHER = $Publisher; VERSION = $Version; PUBLISHER_DISPLAY_NAME = $PublisherDisplayName }.GetEnumerator()) {
  $manifest = $manifest.Replace("@@$($pair.Key)@@", [Security.SecurityElement]::Escape($pair.Value))
}
if ($manifest -match '@@') { throw "an unfilled token is left in the manifest" }
Set-Content (Join-Path $stage "AppxManifest.xml") $manifest -Encoding UTF8

# --- the bundled Node is the one we pinned, and the packaged engine runs from this layout ---
$reported = (& (Join-Path $app "node.exe") --version)
if ($reported -ne "v$NodeVersion") { throw "bundled node reports $reported" }

# --- pack, optionally test-sign ---
$msix = Join-Path $Out "DuoDeck-$Version.msix"; Remove-Item $msix -ErrorAction SilentlyContinue
& (Find-SdkTool "makeappx.exe") pack /d $stage /p $msix /o /nv
if ($LASTEXITCODE) { throw "makeappx failed" }
if ($TestSign) {
  $cert = New-SelfSignedCertificate -Type Custom -Subject $Publisher -KeyUsage DigitalSignature -FriendlyName "DuoDeck test" `
    -CertStoreLocation "Cert:\CurrentUser\My" -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")
  $password = ConvertTo-SecureString -String ([guid]::NewGuid().ToString()) -Force -AsPlainText
  $pfx = Join-Path $Out "test-signing.pfx"
  Export-PfxCertificate -Cert $cert -FilePath $pfx -Password $password | Out-Null
  Export-Certificate -Cert $cert -FilePath (Join-Path $Out "test-signing.cer") | Out-Null
  $plain = [Net.NetworkCredential]::new("", $password).Password
  & (Find-SdkTool "signtool.exe") sign /fd SHA256 /f $pfx /p $plain $msix
  if ($LASTEXITCODE) { throw "signtool failed" }
  Remove-Item $pfx   # the throwaway key does not outlive the run
}
Get-Item $msix | Select-Object Name, Length
