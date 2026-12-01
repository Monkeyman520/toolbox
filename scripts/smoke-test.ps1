param(
    [string]$Bin = ""
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
Push-Location $RootDir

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

function Invoke-Fsm {
    param(
        [string]$Exe,
        [string[]]$CmdArgs,
        [int]$ExpectedExit = 0
    )
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & $Exe @CmdArgs
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevPref
    }
    if ($code -ne $ExpectedExit) {
        throw "fsm-cli $($CmdArgs -join ' ') exited with $code, expected $ExpectedExit"
    }
}

function Assert-FilesEqual {
    param([string]$PathA, [string]$PathB)
    $HashA = Get-Sha256Hex -Path $PathA
    $HashB = Get-Sha256Hex -Path $PathB
    if ($HashA -ne $HashB) {
        throw "File mismatch: $PathA ($HashA) != $PathB ($HashB)"
    }
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("fsm-smoke-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    if ($Bin -eq "") {
        & cargo build -p fsm-cli
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
        $Bin = Join-Path $RootDir "target\debug\fsm-cli.exe"
    }
    if (-not (Test-Path $Bin)) {
        throw "fsm-cli binary not found: $Bin"
    }

    # Generate 5.5 MiB deterministic random-like sample file.
    $Src = Join-Path $TmpDir "sample.bin"
    $Bytes = New-Object byte[] 5767168
    $Rng = [System.Random]::new(2026)
    $Rng.NextBytes($Bytes)
    [System.IO.File]::WriteAllBytes($Src, $Bytes)

    Write-Host "==> [1/6] Raw split, verify, and strict verified merge"
    $RawDir = Join-Path $TmpDir "raw"
    $RawMeta = Join-Path $RawDir "sample.bin.meta.json"
    $RawOut = Join-Path $TmpDir "raw_out.bin"
    Invoke-Fsm $Bin @("split", $Src, "-o", $RawDir, "-s", "512K", "--format", "raw", "-w", "2")
    Invoke-Fsm $Bin @("verify", $RawMeta, "-w", "2")
    Invoke-Fsm $Bin @("merge", $RawMeta, "-o", $RawOut, "--strict", "--verify-output")
    Assert-FilesEqual $Src $RawOut

    Write-Host "==> [2/6] Embedded split (-s 1M hard cap + --with-file-hash)"
    $EmbDir = Join-Path $TmpDir "emb"
    Invoke-Fsm $Bin @("split", $Src, "-o", $EmbDir, "-s", "1M", "--format", "embedded", "--with-file-hash", "-w", "2")
    Get-ChildItem -Path $EmbDir -Filter "*.fsm" | ForEach-Object {
        if ($_.Length -gt 1048576) {
            throw "Chunk $($_.FullName) exceeded 1 MiB cap ($($_.Length) bytes)"
        }
    }

    Write-Host "==> [3/6] Rename-resilient embedded verify & merge"
    $RenDir = Join-Path $TmpDir "renamed"
    New-Item -ItemType Directory -Force -Path $RenDir | Out-Null
    $idx = 0
    Get-ChildItem -Path $EmbDir -Filter "*.fsm" | ForEach-Object {
        Copy-Item $_.FullName (Join-Path $RenDir "mystery_$idx.blob")
        $idx++
    }
    $EmbOut = Join-Path $TmpDir "emb_out.bin"
    Invoke-Fsm $Bin @("verify", $RenDir, "-w", "2")
    Invoke-Fsm $Bin @("merge", $RenDir, "-o", $EmbOut, "--strict", "--verify-output")
    Assert-FilesEqual $Src $EmbOut

    Write-Host "==> [4/6] Tamper chunk 10 -> verify fail -> sparse merge -> --chunks 10 -> --patch 10"
    [System.IO.File]::WriteAllText((Join-Path $RawDir "sample.bin.part0010"), "corrupt")
    Invoke-Fsm $Bin @("verify", $RawMeta) -ExpectedExit 1
    $SparseOut = Join-Path $TmpDir "sparse_out.bin"
    Invoke-Fsm $Bin @("merge", $RawMeta, "-o", $SparseOut, "--sparse")
    Invoke-Fsm $Bin @("split", $Src, "-o", $RawDir, "--chunks", "10")
    Invoke-Fsm $Bin @("merge", $RawMeta, "-o", $SparseOut, "--patch", "10", "--strict", "--verify-output")
    Assert-FilesEqual $Src $SparseOut

    Write-Host "==> [5/6] Resumable merge (--resume --strict) pause and recovery"
    [System.IO.File]::WriteAllText((Join-Path $RawDir "sample.bin.part0005"), "corrupt")
    $ResumedOut = Join-Path $TmpDir "resumed.bin"
    Invoke-Fsm $Bin @("merge", $RawMeta, "-o", $ResumedOut, "--resume", "--strict") -ExpectedExit 1
    if (-not (Test-Path "$ResumedOut.merging.tmp")) { throw "Missing .merging.tmp" }
    if (-not (Test-Path "$ResumedOut.merging.state.json")) { throw "Missing .merging.state.json" }
    Invoke-Fsm $Bin @("split", $Src, "-o", $RawDir, "--chunks", "5")
    Invoke-Fsm $Bin @("merge", $RawMeta, "-o", $ResumedOut, "--resume", "--strict", "--verify-output")
    Assert-FilesEqual $Src $ResumedOut
    if (Test-Path "$ResumedOut.merging.state.json") { throw "State file was not cleaned up" }

    Write-Host "==> [6/6] Embedded --verify-output without --with-file-hash must fail"
    $NoHashDir = Join-Path $TmpDir "nohash"
    $NoHashOut = Join-Path $TmpDir "nohash_out.bin"
    Invoke-Fsm $Bin @("split", $Src, "-o", $NoHashDir, "-s", "2M", "--format", "embedded")
    Invoke-Fsm $Bin @("merge", $NoHashDir, "-o", $NoHashOut, "--verify-output") -ExpectedExit 1

    Write-Host "==> All fsm-cli smoke tests PASSED!"
} finally {
    Pop-Location
    if (Test-Path $TmpDir) {
        Remove-Item -Recurse -Force $TmpDir
    }
}
