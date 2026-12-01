param(
    [string]$Target = "",
    [string]$OutDir = "dist",
    [ValidateSet("fsm-cli", "codemode-cli", "hashline-cli", "all")]
    [string]$Package = "fsm-cli"
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

function Get-Sha256Hex {
    param([string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        $hashBytes = $sha.ComputeHash($stream)
        return ([System.BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant()
    } finally {
        $stream.Dispose()
        $sha.Dispose()
    }
}

function Build-And-Package {
    param(
        [string]$CrateName,
        [string]$BinStem,
        [string]$Version,
        [string]$TargetTriple,
        [string]$EffectiveTarget,
        [string]$OutDirFull
    )

    if ($TargetTriple -ne "") {
        Write-Host "==> Building $CrateName v$Version for target $TargetTriple"
        & cargo build --release -p $CrateName --target $TargetTriple
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed for $CrateName with exit code $LASTEXITCODE" }
        $BinDir = Join-Path "target" (Join-Path $TargetTriple "release")
    } else {
        Write-Host "==> Building $CrateName v$Version for host ($EffectiveTarget)"
        & cargo build --release -p $CrateName
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed for $CrateName with exit code $LASTEXITCODE" }
        $BinDir = Join-Path "target" "release"
    }

    $BinName = if ($EffectiveTarget -like "*windows*") { "$BinStem.exe" } else { $BinStem }
    $BinPath = Join-Path (Resolve-Path $BinDir).Path $BinName
    if (-not (Test-Path $BinPath)) {
        throw "Expected binary not found at $BinPath"
    }

    $ArchiveBase = "$BinStem-v$Version-$EffectiveTarget"
    $ArchivePath = Join-Path $OutDirFull "$ArchiveBase.zip"
    if (Test-Path $ArchivePath) {
        Remove-Item -Force $ArchivePath
    }

    $zip = [System.IO.Compression.ZipFile]::Open($ArchivePath, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $BinPath, $BinName) | Out-Null
    } finally {
        $zip.Dispose()
    }

    $Hash = Get-Sha256Hex -Path $ArchivePath
    $ChecksumPath = "$ArchivePath.sha256"
    "$Hash  $(Split-Path -Leaf $ArchivePath)" | Set-Content -Path $ChecksumPath -Encoding ASCII

    Write-Host "==> Packaged: $ArchivePath"
    Write-Host "==> Checksum: $ChecksumPath"
}

$RootDir = Split-Path -Parent $PSScriptRoot
Push-Location $RootDir

try {
    $VersionLine = Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $VersionLine) {
        throw "Could not determine workspace version from Cargo.toml"
    }
    $Version = $VersionLine.Matches[0].Groups[1].Value

    $HostLine = (& rustc -vV) | Select-String -Pattern '^host:\s*(.+)$' | Select-Object -First 1
    $HostTriple = $HostLine.Matches[0].Groups[1].Value.Trim()
    $EffectiveTarget = if ($Target -ne "") { $Target } else { $HostTriple }

    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    $OutDirFull = (Resolve-Path $OutDir).Path

    $Packages = switch ($Package) {
        "fsm-cli"      { @(@{ Crate = "fsm-cli"; Bin = "fsm-cli" }) }
        "codemode-cli" { @(@{ Crate = "codemode-cli"; Bin = "codemode" }) }
        "hashline-cli" { @(@{ Crate = "hashline-cli"; Bin = "hashline" }) }
        "all"          { @(@{ Crate = "fsm-cli"; Bin = "fsm-cli" }, @{ Crate = "codemode-cli"; Bin = "codemode" }, @{ Crate = "hashline-cli"; Bin = "hashline" }) }
    }

    foreach ($Item in $Packages) {
        Build-And-Package -CrateName $Item.Crate -BinStem $Item.Bin -Version $Version -TargetTriple $Target -EffectiveTarget $EffectiveTarget -OutDirFull $OutDirFull
    }
} finally {
    Pop-Location
}
