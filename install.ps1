# Cairnex installer for Windows (SPEC-004 sections 8, 9).
#
#   irm https://raw.githubusercontent.com/aturcino/cairnex/main/install.ps1 | iex
#
# Downloads the release binary, verifies it against the release's SHA256SUMS,
# and installs it to %LOCALAPPDATA%\cairnex\bin. No admin rights, and it does
# not change PATH (it tells you how).
#
# Parameters: -Dir <path>  install directory;  -Version <tag>  release tag.
# Environment (mirrors and tests): CAIRNEX_REPO, CAIRNEX_BASE_URL (a URL or a
# local directory).
param(
  [string]$Dir = (Join-Path $env:LOCALAPPDATA 'cairnex\bin'),
  [string]$Version = 'latest'
)
$ErrorActionPreference = 'Stop'

function Fail($msg) { Write-Error "install.ps1: $msg"; exit 1 }

$repo = if ($env:CAIRNEX_REPO) { $env:CAIRNEX_REPO } else { 'aturcino/cairnex' }
if ($env:CAIRNEX_BASE_URL) { $base = $env:CAIRNEX_BASE_URL }
elseif ($Version -eq 'latest') { $base = "https://github.com/$repo/releases/latest/download" }
else { $base = "https://github.com/$repo/releases/download/$Version" }

$arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
if ($arch -ne 'X64') { Fail "unsupported CPU architecture '$arch' (x86_64 only)" }
$asset = 'cairnex-x86_64-pc-windows-msvc.zip'
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("cairnex-install-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
  function Get-File($name) {
    $dest = Join-Path $tmp $name
    if (Test-Path -LiteralPath $base -PathType Container) { Copy-Item (Join-Path $base $name) $dest }
    else { Invoke-WebRequest -UseBasicParsing -Uri "$base/$name" -OutFile $dest }
  }
  Write-Host "Downloading $asset ..."
  try { Get-File $asset; Get-File 'SHA256SUMS' } catch { Fail "download failed: $base ($($_.Exception.Message))" }

  $line = Get-Content (Join-Path $tmp 'SHA256SUMS') | Where-Object { $_ -match "\s$([regex]::Escape($asset))$" } | Select-Object -First 1
  if (-not $line) { Fail "$asset is not listed in SHA256SUMS" }
  $want = ($line -split '\s+')[0].ToLower()
  $got = (Get-FileHash -Algorithm SHA256 (Join-Path $tmp $asset)).Hash.ToLower()
  if ($want -ne $got) { Fail "checksum mismatch for $asset (expected $want, got $got); nothing was installed" }

  Expand-Archive -Path (Join-Path $tmp $asset) -DestinationPath (Join-Path $tmp 'x')
  $exe = Join-Path $tmp 'x\cairnex.exe'
  if (-not (Test-Path $exe)) { Fail 'the archive does not contain cairnex.exe' }
  New-Item -ItemType Directory -Force -Path $Dir | Out-Null
  Copy-Item $exe (Join-Path $Dir 'cairnex.exe') -Force
  Write-Host "Installed cairnex to $(Join-Path $Dir 'cairnex.exe')"
  if (($env:PATH -split ';') -notcontains $Dir) {
    Write-Host "Note: $Dir is not on your PATH. Run it as: & '$(Join-Path $Dir 'cairnex.exe')' dev --demo"
  }
  Write-Host 'Next: cairnex dev --demo'
} finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
