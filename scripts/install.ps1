param(
    [string[]]$Package = @("all"),
    [string]$InstallDir = "",
    [switch]$SetupPlugin,
    [switch]$Help
)

$ErrorActionPreference = "Stop"

if ($Help) {
    @"
Usage: ./scripts/install.ps1 [OPTIONS]

Install one or more toolbox CLIs locally from source via ``cargo install --path``.

Options:
  -Package <pkg[,pkg...]>   Package(s) to install: fsm-cli, codemode-cli, hashline-cli, or all (default: all).
                            Supports comma-separated values or PowerShell arrays.
  -InstallDir <dir>         Optional Cargo install root passed to ``cargo install --root <dir>``.
                            Binaries are installed into <dir>\bin\ (default: `$env:CARGO_HOME\bin or ~\.cargo\bin).
  -SetupPlugin              After installing binaries, invoke ``codemode install`` and/or ``hashline install``
                            for selected plugin-capable tools (never modifies ~\.gemini\config\config.json).
  -Help                     Show this help message.

Examples:
  ./scripts/install.ps1
  ./scripts/install.ps1 -Package codemode-cli,hashline-cli -InstallDir D:\tools\toolbox
  ./scripts/install.ps1 -Package all -InstallDir D:\tools\toolbox -SetupPlugin
"@
    exit 0
}

$AllCatalog = @(
    @{ Crate = "fsm-cli";      Bin = "fsm-cli";  CratePath = "crates/fsm-cli";      HasPlugin = $false },
    @{ Crate = "codemode-cli"; Bin = "codemode"; CratePath = "crates/codemode-cli"; HasPlugin = $true  },
    @{ Crate = "hashline-cli"; Bin = "hashline"; CratePath = "crates/hashline-cli"; HasPlugin = $true  }
)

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

function Normalize-PathForCompare {
    param([string]$Path)
    return [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/').ToLowerInvariant()
}

$RootDir = Split-Path -Parent $PSScriptRoot
Push-Location $RootDir

try {
    $Selected = Resolve-SelectedPackages -RawPackages $Package

    $InstallRootFull = ""
    if ($InstallDir -ne "") {
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        $InstallRootFull = (Resolve-Path $InstallDir).Path
        $BinDirFull = Join-Path $InstallRootFull "bin"
    } else {
        $CargoHome = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
            $env:CARGO_HOME
        } else {
            Join-Path $HOME ".cargo"
        }
        $BinDirFull = Join-Path $CargoHome "bin"
    }

    $InstalledPaths = @()
    foreach ($item in $Selected) {
        $cargoArgs = @("install", "--path", $item.CratePath, "--force")
        if ($InstallRootFull -ne "") {
            $cargoArgs += @("--root", $InstallRootFull)
        }

        Write-Host "==> Installing $($item.Crate) via: cargo $($cargoArgs -join ' ')"
        & cargo @cargoArgs
        if ($LASTEXITCODE -ne 0) {
            throw "cargo install failed for $($item.Crate) with exit code $LASTEXITCODE"
        }

        $exeSuffix = if ($IsWindows -or $env:OS -eq "Windows_NT") { ".exe" } else { "" }
        $binFile = Join-Path $BinDirFull "$($item.Bin)$exeSuffix"
        if (-not (Test-Path $binFile)) {
            throw "Expected installed binary not found at $binFile"
        }
        $InstalledPaths += @{ Item = $item; Path = $binFile }
    }

    if ($SetupPlugin) {
        $pluginCount = 0
        foreach ($entry in $InstalledPaths) {
            if ($entry.Item.HasPlugin) {
                $pluginCount++
                Write-Host "==> Setting up plugin via: $($entry.Path) install"
                & $entry.Path install
                if ($LASTEXITCODE -ne 0) {
                    throw "Plugin setup failed for $($entry.Item.Bin) with exit code $LASTEXITCODE"
                }
            }
        }
        if ($pluginCount -eq 0) {
            Write-Host "==> -SetupPlugin specified, but none of the selected packages provide an agent plugin (skipped)."
        }
    }

    Write-Host ""
    Write-Host "==> Installation complete"
    Write-Host "    Destination bin dir: $BinDirFull"
    foreach ($entry in $InstalledPaths) {
        Write-Host "    - $($entry.Item.Bin): $($entry.Path)"
    }

    $normalizedBin = Normalize-PathForCompare -Path $BinDirFull
    $pathEntries = ($env:PATH -split ';') | Where-Object { -not [string]::IsNullOrWhiteSpace($_) } | ForEach-Object {
        try { Normalize-PathForCompare -Path $_ } catch { "" }
    }
    if ($pathEntries -notcontains $normalizedBin) {
        Write-Host ""
        Write-Host "NOTE: '$BinDirFull' is not currently on PATH."
        Write-Host "      Add it to your user PATH or run: `$env:PATH = `"$BinDirFull;`$env:PATH`""
    }
} finally {
    Pop-Location
}
