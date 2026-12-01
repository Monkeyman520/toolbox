param(
    [string]$Bin = ""
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
Push-Location $RootDir

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("hashline-smoke-" + [System.Guid]::NewGuid().ToString("N"))
$StateDir = Join-Path $TmpDir "state"
$WorkDir = Join-Path $TmpDir "ws"
New-Item -ItemType Directory -Force -Path $StateDir, $WorkDir | Out-Null

try {
    if ($Bin -eq "") {
        & cargo build -p hashline-cli
        if ($LASTEXITCODE -ne 0) { throw "cargo build -p hashline-cli failed" }
        $Bin = Join-Path $RootDir "target\debug\hashline.exe"
    }
    if (-not (Test-Path $Bin)) {
        throw "hashline binary not found: $Bin"
    }

    Set-Content -Path (Join-Path $WorkDir "demo.rs") -Value "pub fn hello() -> i32 {`n    let value = 1;`n    value`n}`n" -NoNewline

    Write-Host "==> [1/4] Read -> Replace -> Undo CLI smoke"
    $ReadJson = (& $Bin --cwd $WorkDir --state-dir $StateDir --session smoke --json read demo.rs) | Out-String | ConvertFrom-Json
    if (-not $ReadJson.ok) { throw "read failed" }
    $A1 = $ReadJson.lines[1].anchor

    & $Bin --cwd $WorkDir --state-dir $StateDir --session smoke replace --remove-from $A1 --remove-to $A1 --text "    let value = 42;" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "replace failed" }
    if (-not ((Get-Content -Raw (Join-Path $WorkDir "demo.rs")) -match 'let value = 42;')) {
        throw "replace did not update file"
    }

    & $Bin --cwd $WorkDir --state-dir $StateDir --session smoke undo demo.rs | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "undo failed" }
    if (-not ((Get-Content -Raw (Join-Path $WorkDir "demo.rs")) -match 'let value = 1;')) {
        throw "undo did not restore file"
    }

    Write-Host "==> [2/4] Grep & Outline CLI smoke"
    $GrepJson = (& $Bin --cwd $WorkDir --state-dir $StateDir --session smoke --json grep hello) | Out-String | ConvertFrom-Json
    if ($GrepJson.matches -lt 1) { throw "grep found no matches" }

    $OutJson = (& $Bin --cwd $WorkDir --state-dir $StateDir --session smoke --json outline demo.rs) | Out-String | ConvertFrom-Json
    if ($OutJson.lines.Count -lt 1) { throw "outline returned no symbols" }

    Write-Host "==> [3/4] MCP stdio initialize handshake"
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Bin
    $psi.Arguments = "--cwd `"$WorkDir`" --state-dir `"$StateDir`" mcp"
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $proc = [System.Diagnostics.Process]::Start($psi)
    $proc.StandardInput.WriteLine('{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}')
    $proc.StandardInput.Close()
    $InitResp = $proc.StandardOutput.ReadToEnd().Trim()
    $proc.WaitForExit()
    if ($proc.ExitCode -ne 0) { throw "mcp exited non-zero ($($proc.ExitCode))" }
    $InitObj = $InitResp | ConvertFrom-Json
    if ($InitObj.result.serverInfo.name -ne "hashline") { throw "unexpected MCP serverInfo: $InitResp" }

    Write-Host "==> [4/4] print-config generic snippet"
    $Cfg = (& $Bin print-config --host generic) | Out-String | ConvertFrom-Json
    if ($Cfg.mcpServers.hashline.args[0] -ne "mcp") { throw "unexpected print-config output" }

    Write-Host "==> All hashline smoke tests PASSED!"
} finally {
    Pop-Location
    if (Test-Path $TmpDir) {
        Remove-Item -Recurse -Force $TmpDir
    }
}
