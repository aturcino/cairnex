# SPEC-004 T4 for install.ps1: fake local release, good and bad checksums.
$ErrorActionPreference = 'Stop'
$ps = Join-Path $PSHOME 'powershell.exe'
function Install($dir) {
  $p = Start-Process -FilePath $ps -Wait -PassThru -WindowStyle Hidden -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $root 'install.ps1'), '-Dir', $dir)
  return $p.ExitCode
}
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$work = Join-Path ([IO.Path]::GetTempPath()) ("cairnex-ps-test-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work | Out-Null
try {
  $rel = Join-Path $work 'release'; $pkg = Join-Path $work 'pkg'
  New-Item -ItemType Directory -Path $rel, $pkg | Out-Null
  Set-Content (Join-Path $pkg 'cairnex.exe') 'fake binary'
  $zip = Join-Path $rel 'cairnex-x86_64-pc-windows-msvc.zip'
  Compress-Archive -Path (Join-Path $pkg 'cairnex.exe') -DestinationPath $zip
  $hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
  Set-Content (Join-Path $rel 'SHA256SUMS') "$hash  cairnex-x86_64-pc-windows-msvc.zip"
  $env:CAIRNEX_BASE_URL = $rel

  # 1. Good release installs.
  if ((Install (Join-Path $work 'bin')) -ne 0) { throw 'FAIL: good release was rejected' }
  if (-not (Test-Path (Join-Path $work 'bin\cairnex.exe'))) { throw 'FAIL: binary not installed' }

  # 2. Wrong checksum fails and installs nothing.
  Set-Content (Join-Path $rel 'SHA256SUMS') ('0' * 64 + '  cairnex-x86_64-pc-windows-msvc.zip')
  if ((Install (Join-Path $work 'bin2')) -eq 0) { throw 'FAIL: accepted a wrong checksum' }
  if (Test-Path (Join-Path $work 'bin2\cairnex.exe')) { throw 'FAIL: installed despite mismatch' }
  Write-Host 'OK: install.ps1'
} finally {
  Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
