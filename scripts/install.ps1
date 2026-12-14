# Standalone installer for dpdm-fast (Windows, zero Node.js required)
# Usage:
#   irm https://raw.githubusercontent.com/GrinZero/dpdm-fast/master/scripts/install.ps1 | iex

$ErrorActionPreference = 'Stop'

$Repo = 'GrinZero/dpdm-fast'
$Version = if ($env:DPDM_VERSION) { $env:DPDM_VERSION } else { 'latest' }
$InstallDir = if ($env:DPDM_INSTALL_DIR) { $env:DPDM_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'dpdm\bin' }

$Arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
switch ($Arch) {
  'X64'   { $Triple = 'x86_64-pc-windows-msvc' }
  'Arm64' { $Triple = 'aarch64-pc-windows-msvc' }
  default { throw "Unsupported Windows architecture: $Arch" }
}

if ($Version -eq 'latest') {
  $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
  $Tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
  $BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
}

$Archive = "dpdm-$Triple.zip"
$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("dpdm-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
  $ArchivePath = Join-Path $TmpDir $Archive
  Write-Host "Downloading $Archive..."
  Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath -UseBasicParsing

  $SumsPath = Join-Path $TmpDir 'SHA256SUMS.txt'
  try {
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsPath -UseBasicParsing
    $ExpectedLine = Get-Content $SumsPath | Where-Object { $_ -match "\s+$Archive$" } | Select-Object -First 1
    if ($ExpectedLine) {
      $Expected = ($ExpectedLine -split '\s+')[0].ToLower()
      $Actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLower()
      if ($Actual -ne $Expected) {
        throw "Checksum verification failed for $Archive! Expected $Expected, got $Actual"
      }
      Write-Host "Verified SHA256 checksum."
    }
  } catch {
    if ($_.Exception.Message -like 'Checksum verification failed*') { throw }
  }

  New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
  Expand-Archive -Path $ArchivePath -DestinationPath $InstallDir -Force
  Write-Host "Installed dpdm.exe to $InstallDir\dpdm.exe"

  $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
  if (-not ($UserPath -split ';' | Where-Object { $_ -eq $InstallDir })) {
    $NewPath = if ([string]::IsNullOrWhiteSpace($UserPath)) { $InstallDir } else { "$UserPath;$InstallDir" }
    [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
    Write-Host "Added $InstallDir to your user PATH. Restart your terminal to use 'dpdm'."
  }
} finally {
  Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue
}
