param(
    [string]$Target = "",
    [string]$OutDir = "dist",
    [string[]]$Package = @("fsm-cli"),
    [switch]$Bundle,
    [switch]$BundleOnly
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)

$AllCatalog = @(
    @{ Crate = "fsm-cli";      Bin = "fsm-cli";  Manifest = "crates/fsm-cli/Cargo.toml" },
    @{ Crate = "codemode-cli"; Bin = "codemode"; Manifest = "crates/codemode-cli/Cargo.toml" },
    @{ Crate = "hashline-cli"; Bin = "hashline"; Manifest = "crates/hashline-cli/Cargo.toml" }
)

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

function Write-Utf8Lf {
    param([string]$Path, [string]$Text)
    [System.IO.File]::WriteAllText($Path, $Text, $Utf8NoBom)
}

function Get-CargoSectionVersion {
    param([string]$ManifestPath, [string]$SectionName)
    $inSection = $false
    foreach ($line in Get-Content -Path $ManifestPath) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[(.+)\]$') {
            $inSection = ($Matches[1].Trim() -eq $SectionName)
            continue
        }
        if ($inSection -and $trimmed -match '^version\s*=\s*"([^"]+)"') {
            return $Matches[1]
        }
    }
    throw "Could not determine version in [$SectionName] of $ManifestPath"
}

function Resolve-SelectedPackages {
    param([string[]]$RawPackages)

    $requested = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($entry in $RawPackages) {
        if ([string]::IsNullOrWhiteSpace($entry)) { continue }
        foreach ($part in ($entry -split ',')) {
            $token = $part.Trim()
            if ($token -eq "") { continue }
            switch ($token) {
                "fsm-cli"      { [void]$requested.Add("fsm-cli") }
                "codemode-cli" { [void]$requested.Add("codemode-cli") }
                "hashline-cli" { [void]$requested.Add("hashline-cli") }
                "all" {
                    [void]$requested.Add("fsm-cli")
                    [void]$requested.Add("codemode-cli")
                    [void]$requested.Add("hashline-cli")
                }
                default {
                    throw "Unknown package '$token' (expected fsm-cli, codemode-cli, hashline-cli, or all)"
                }
            }
        }
    }

    if ($requested.Count -eq 0) {
        throw "No packages selected. Specify fsm-cli, codemode-cli, hashline-cli, or all."
    }

    $ordered = @()
    foreach ($item in $AllCatalog) {
        if ($requested.Contains($item.Crate)) {
            $ordered += $item
        }
    }
    return ,$ordered
}

function New-ArchiveWithChecksum {
    param(
        [string]$ArchiveBase,
        [string]$BinDirFull,
        [string[]]$BinNames,
        [string]$EffectiveTarget,
        [string]$OutDirFull
    )

    if ($EffectiveTarget -like "*windows*") {
        $ArchivePath = Join-Path $OutDirFull "$ArchiveBase.zip"
        if (Test-Path $ArchivePath) {
            Remove-Item -Force $ArchivePath
        }
        $zip = [System.IO.Compression.ZipFile]::Open($ArchivePath, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($binName in $BinNames) {
                $binPath = Join-Path $BinDirFull $binName
                [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $binPath, $binName) | Out-Null
            }
        } finally {
            $zip.Dispose()
        }
    } else {
        $ArchivePath = Join-Path $OutDirFull "$ArchiveBase.tar.gz"
        if (Test-Path $ArchivePath) {
            Remove-Item -Force $ArchivePath
        }
        $tarArgs = @("-czf", $ArchivePath, "-C", $BinDirFull) + $BinNames
        & tar @tarArgs
        if ($LASTEXITCODE -ne 0) { throw "tar failed creating $ArchivePath with exit code $LASTEXITCODE" }
    }

    $Hash = Get-Sha256Hex -Path $ArchivePath
    $Leaf = Split-Path -Leaf $ArchivePath
    $ChecksumPath = "$ArchivePath.sha256"
    Write-Utf8Lf -Path $ChecksumPath -Text "$Hash  $Leaf`n"

    Write-Host "==> Packaged: $ArchivePath"
    Write-Host "==> Checksum: $ChecksumPath"
    return $ArchivePath
}

function Update-Sha256Sums {
    param([string]$OutDirFull)

    $entries = @()
    foreach ($shaFile in (Get-ChildItem -Path $OutDirFull -Filter "*.sha256" -File | Sort-Object Name)) {
        $archiveName = $shaFile.Name.Substring(0, $shaFile.Name.Length - ".sha256".Length)
        $archivePath = Join-Path $OutDirFull $archiveName
        if (-not (Test-Path $archivePath)) {
            continue
        }
        $line = (Get-Content -Path $shaFile.FullName -Raw).Trim()
        if ($line -ne "") {
            $entries += [PSCustomObject]@{ Archive = $archiveName; Line = $line }
        }
    }

    $sortedLines = @($entries | Sort-Object Archive | ForEach-Object { $_.Line })
    $sumsPath = Join-Path $OutDirFull "SHA256SUMS.txt"
    $content = if ($sortedLines.Count -gt 0) { ($sortedLines -join "`n") + "`n" } else { "" }
    Write-Utf8Lf -Path $sumsPath -Text $content
    Write-Host "==> Checksums summary: $sumsPath"
}

$RootDir = Split-Path -Parent $PSScriptRoot
Push-Location $RootDir

try {
    $Selected = Resolve-SelectedPackages -RawPackages $Package
    $EmitBundle = [bool]($Bundle -or $BundleOnly)
    $EmitIndividuals = -not [bool]$BundleOnly

    if ($EmitBundle -and $Selected.Count -ne $AllCatalog.Count) {
        $selectedNames = ($Selected | ForEach-Object { $_.Crate }) -join ", "
        throw "-Bundle / -BundleOnly requires all 3 packages (fsm-cli, codemode-cli, hashline-cli); got: $selectedNames"
    }

    $SuiteVersion = Get-CargoSectionVersion -ManifestPath "Cargo.toml" -SectionName "workspace.package"

    $HostLine = (& rustc -vV) | Select-String -Pattern '^host:\s*(.+)$' | Select-Object -First 1
    $HostTriple = $HostLine.Matches[0].Groups[1].Value.Trim()
    $EffectiveTarget = if ($Target -ne "") { $Target } else { $HostTriple }

    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    $OutDirFull = (Resolve-Path $OutDir).Path

    $CargoArgs = @("build", "--release")
    foreach ($item in $Selected) {
        $CargoArgs += @("-p", $item.Crate)
    }
    $TargetRoot = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) { $env:CARGO_TARGET_DIR } else { "target" }
    if ($Target -ne "") {
        $CargoArgs += @("--target", $Target)
        $BinDir = Join-Path $TargetRoot (Join-Path $Target "release")
    } else {
        $BinDir = Join-Path $TargetRoot "release"
    }

    $SelectedSummary = ($Selected | ForEach-Object { $_.Crate }) -join ", "
    Write-Host "==> Building [$SelectedSummary] for target $EffectiveTarget"
    & cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed for [$SelectedSummary] with exit code $LASTEXITCODE"
    }

    $BinDirFull = (Resolve-Path $BinDir).Path
    $IsWindowsTarget = $EffectiveTarget -like "*windows*"

    $BuiltBinNames = @()
    foreach ($item in $Selected) {
        $binName = if ($IsWindowsTarget) { "$($item.Bin).exe" } else { $item.Bin }
        $binPath = Join-Path $BinDirFull $binName
        if (-not (Test-Path $binPath)) {
            throw "Expected binary not found at $binPath"
        }
        $BuiltBinNames += $binName

        if ($EmitIndividuals) {
            $crateVersion = Get-CargoSectionVersion -ManifestPath $item.Manifest -SectionName "package"
            $archiveBase = "$($item.Bin)-v$crateVersion-$EffectiveTarget"
            [void](New-ArchiveWithChecksum -ArchiveBase $archiveBase -BinDirFull $BinDirFull -BinNames @($binName) -EffectiveTarget $EffectiveTarget -OutDirFull $OutDirFull)
        }
    }

    if ($EmitBundle) {
        $bundleBase = "toolbox-v$SuiteVersion-$EffectiveTarget"
        [void](New-ArchiveWithChecksum -ArchiveBase $bundleBase -BinDirFull $BinDirFull -BinNames $BuiltBinNames -EffectiveTarget $EffectiveTarget -OutDirFull $OutDirFull)
    }

    Update-Sha256Sums -OutDirFull $OutDirFull
} finally {
    Pop-Location
}
