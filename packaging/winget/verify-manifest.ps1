# verify-manifest.ps1 - prove the winget installer manifest still describes a real MSI.
#
# The installer manifest pins three facts that are copied by hand from a built MSI:
#   InstallerSha256  the digest of the file served at InstallerUrl
#   ProductCode      read from the MSI Property table
#   UpgradeCode      the fixed identity contract in packaging/msi/Package.wxs
# Any rebuild produces a different ProductCode and digest, so the manifest silently rots the
# moment the pinned artifact is replaced. This script makes that rot detectable.
#
# Usage:
#   .\verify-manifest.ps1                       # verify the published InstallerUrl (downloads it)
#   .\verify-manifest.ps1 -MsiPath <file.msi>   # verify a local MSI instead of downloading
#   .\verify-manifest.ps1 -Offline              # only check the manifest's internal consistency
#
# Exit codes: 0 = manifest matches, 1 = drift or unreadable input.

param(
    [string]$MsiPath = "",
    [switch]$Offline,
    [string]$ManifestPath = "$PSScriptRoot\vindeckyy.Slipstream.installer.yaml"
)

$ErrorActionPreference = 'Stop'
$failures = @()
$notes = @()

function Read-ManifestValue {
    param([string]$Path, [string]$Key)
    $line = Select-String -Path $Path -Pattern "^\s*$Key\s*:" | Select-Object -First 1
    if (-not $line) { return $null }
    return (($line.Line -split ':', 2)[1]).Trim().Trim('"')
}

function Get-MsiProperty {
    param([string]$Path, [string]$Property)
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.GetType().InvokeMember('OpenDatabase', 'InvokeMethod', $null, $installer, @($Path, 0))
    $view = $db.GetType().InvokeMember('OpenView', 'InvokeMethod', $null, $db, @("SELECT Value FROM Property WHERE Property='$Property'"))
    $view.GetType().InvokeMember('Execute', 'InvokeMethod', $null, $view, $null) | Out-Null
    $rec = $view.GetType().InvokeMember('Fetch', 'InvokeMethod', $null, $view, $null)
    if (-not $rec) { return $null }
    return $rec.GetType().InvokeMember('StringData', 'GetProperty', $null, $rec, @(1))
}

function Get-Sha256Hex {
    param([string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $fs = [System.IO.File]::OpenRead($Path)
    try { $bytes = $sha.ComputeHash($fs) } finally { $fs.Dispose(); $sha.Dispose() }
    return ([System.BitConverter]::ToString($bytes)).Replace('-', '').ToLower()
}

if (-not (Test-Path -LiteralPath $ManifestPath)) { throw "manifest not found: $ManifestPath" }

"manifest=$ManifestPath"
$id            = Read-ManifestValue $ManifestPath 'PackageIdentifier'
$version       = Read-ManifestValue $ManifestPath 'PackageVersion'
$installerUrl  = Read-ManifestValue $ManifestPath 'InstallerUrl'
$installerSha  = Read-ManifestValue $ManifestPath 'InstallerSha256'
$productCode   = Read-ManifestValue $ManifestPath 'ProductCode'
$upgradeCode   = (Select-String -Path $ManifestPath -Pattern 'UpgradeCode\s*:\s*"(\{[0-9A-Fa-f-]+\})"' |
                  Select-Object -First 1).Matches.Groups[1].Value

"PackageIdentifier=$id"
"PackageVersion=$version"
"InstallerUrl=$installerUrl"
"InstallerSha256=$installerSha"
"ProductCode=$productCode"
"UpgradeCode=$upgradeCode"

if (-not $installerSha -or $installerSha.Length -ne 64) { $failures += "InstallerSha256 is missing or not 64 hex chars" }
if (-not $productCode) { $failures += "ProductCode is missing" }
if (-not $upgradeCode) { $failures += "UpgradeCode is missing" }

if ($Offline) {
    "mode=offline (manifest internal consistency only)"
} else {
    if (-not $MsiPath) {
        $MsiPath = Join-Path $env:TEMP ("winget-verify-" + [guid]::NewGuid().ToString('N') + ".msi")
        "downloading $installerUrl"
        Invoke-WebRequest -Uri $installerUrl -OutFile $MsiPath -UseBasicParsing -TimeoutSec 300
        $notes += "downloaded from InstallerUrl"
    }
    "msi=$MsiPath"
    if (-not (Test-Path -LiteralPath $MsiPath)) { throw "MSI not found: $MsiPath" }
    "msi_bytes=" + (Get-Item -LiteralPath $MsiPath).Length

    $actualSha = Get-Sha256Hex $MsiPath
    "actual_sha256=$actualSha"
    if ($actualSha -ne $installerSha.ToLower()) {
        $failures += "InstallerSha256 drift: manifest=$installerSha actual=$actualSha"
    }

    $actualProduct = Get-MsiProperty $MsiPath 'ProductCode'
    $actualUpgrade = Get-MsiProperty $MsiPath 'UpgradeCode'
    $actualVersion = Get-MsiProperty $MsiPath 'ProductVersion'
    "actual_ProductCode=$actualProduct"
    "actual_UpgradeCode=$actualUpgrade"
    "actual_ProductVersion=$actualVersion"

    if ($actualProduct -ne $productCode) {
        $failures += "ProductCode drift: manifest=$productCode actual=$actualProduct"
    }
    if ($actualUpgrade -ne $upgradeCode) {
        $failures += "UpgradeCode drift: manifest=$upgradeCode actual=$actualUpgrade"
    }
    if ($actualVersion -and $version -and -not $actualVersion.StartsWith($version)) {
        $failures += "PackageVersion drift: manifest=$version actual=$actualVersion"
    }
}

""
if ($failures.Count -eq 0) {
    "RESULT: MANIFEST_MATCHES"
    foreach ($n in $notes) { "note: $n" }
    exit 0
}
"RESULT: DRIFT_DETECTED"
foreach ($f in $failures) { "  FAIL $f" }
exit 1
