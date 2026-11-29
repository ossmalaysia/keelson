# Keelson installer for Windows.
#   irm https://raw.githubusercontent.com/ossmalaysia/keelson/main/install.ps1 | iex
# Options (environment): KEELSON_VERSION=v0.0.1  KEELSON_INSTALL_DIR=C:\path
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$repo = "ossmalaysia/keelson"
$asset = "keelson-x86_64-pc-windows-msvc.exe"
if ($env:KEELSON_DOWNLOAD_BASE) { $base = $env:KEELSON_DOWNLOAD_BASE }
elseif ($env:KEELSON_VERSION) { $base = "https://github.com/$repo/releases/download/$($env:KEELSON_VERSION)" }
else { $base = "https://github.com/$repo/releases/latest/download" }

if ($env:KEELSON_INSTALL_DIR) { $dir = $env:KEELSON_INSTALL_DIR }
else { $dir = Join-Path $env:LOCALAPPDATA "Programs\keelson" }

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("keelson-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
  Write-Host "keelson: downloading $asset"
  Invoke-WebRequest -UseBasicParsing "$base/$asset" -OutFile (Join-Path $tmp "keelson.exe")
  Invoke-WebRequest -UseBasicParsing "$base/$asset.sha256" -OutFile (Join-Path $tmp "keelson.sha256")
  $expected = ((Get-Content (Join-Path $tmp "keelson.sha256") -Raw).Trim() -split "\s+")[0].ToLower()
  $actual = (Get-FileHash (Join-Path $tmp "keelson.exe") -Algorithm SHA256).Hash.ToLower()
  if (-not $expected -or $expected -ne $actual) { throw "keelson: checksum mismatch, not installing" }
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  Move-Item -Force (Join-Path $tmp "keelson.exe") (Join-Path $dir "keelson.exe")
}
finally { Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue }

$version = & (Join-Path $dir "keelson.exe") --version
Write-Host "keelson: installed $version to $dir\keelson.exe"
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not $userPath) { $userPath = "" }
if (-not (($userPath -split ";") -contains $dir)) {
  [Environment]::SetEnvironmentVariable("Path", (($userPath.TrimEnd(";") + ";" + $dir).TrimStart(";")), "User")
  Write-Host "keelson: added $dir to your PATH. Windows that were already open need closing and reopening."
}
# The saved PATH only reaches terminals opened from now on. Add it to this
# window too, so `keelson serve` works straight after `irm ... | iex`.
if (-not (($env:Path -split ";") -contains $dir)) { $env:Path = $env:Path.TrimEnd(";") + ";" + $dir }
Write-Host "keelson: next, in an empty folder:  keelson serve"
