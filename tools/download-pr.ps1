<#
Downloads the Windows binaries built on GitHub Actions for a pull request.

    pwsh tools/download-pr.ps1 107
    pwsh tools/download-pr.ps1 107 -Run
    pwsh tools/download-pr.ps1 107 -OutDir C:\temp\pr107
#>
param(
    [Parameter(Mandatory, Position = 0)] [int] $Pr,
    [string] $OutDir,
    [string] $Repo = 'orezraey/OpenExplorer',
    [switch] $Run
)
$ErrorActionPreference = 'Stop'

if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
    throw 'GitHub CLI (gh) is required on PATH.'
}

if (-not $OutDir) {
    $OutDir = Join-Path $HOME "Downloads\OpenExplorer-PR-$Pr"
}

$prJson = & gh pr view $Pr -R $Repo --json headRefOid,headRefName,title
if ($LASTEXITCODE -ne 0) {
    throw "Could not query PR #$Pr in $Repo."
}
$prInfo = $prJson | ConvertFrom-Json

$runsJson = & gh run list -R $Repo --commit $prInfo.headRefOid --limit 20 --json databaseId,status,conclusion,url,workflowName
if ($LASTEXITCODE -ne 0) {
    throw "Could not query workflow runs for PR #$Pr."
}
$buildRun = ($runsJson | ConvertFrom-Json) | Where-Object { $_.workflowName -eq 'PR build' } | Select-Object -First 1
if (-not $buildRun) {
    $shortSha = $prInfo.headRefOid.Substring(0, [Math]::Min(7, $prInfo.headRefOid.Length))
    throw "No PR build run found for PR #$Pr ($($prInfo.headRefName) @ $shortSha). It may be a docs-only PR, or pr-build.yml may not be on main yet."
}

if ($buildRun.status -ne 'completed') {
    Write-Host "Waiting for PR build: $($buildRun.url)"
    & gh run watch $buildRun.databaseId -R $Repo --exit-status
    if ($LASTEXITCODE -ne 0) {
        throw "PR build failed or was cancelled: $($buildRun.url)"
    }
} elseif ($buildRun.conclusion -ne 'success') {
    throw "PR build finished with '$($buildRun.conclusion)': $($buildRun.url)"
}

$stage = Join-Path ([IO.Path]::GetTempPath()) ("oe-pr-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path $stage | Out-Null
try {
    & gh run download $buildRun.databaseId -R $Repo -n openexplorer-windows-x64 -D $stage
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to download artifact from $($buildRun.url)"
    }

    $stagedExe = Join-Path $stage 'openexplorer.exe'
    if (-not (Test-Path -LiteralPath $stagedExe)) {
        throw "Downloaded artifact did not contain $stagedExe"
    }

    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    foreach ($name in @('openexplorer.exe', 'openexplorer-cli.exe')) {
        $src = Join-Path $stage $name
        if (Test-Path -LiteralPath $src) {
            Copy-Item -LiteralPath $src -Destination (Join-Path $OutDir $name) -Force
        }
    }
} finally {
    Remove-Item -Recurse -Force -LiteralPath $stage -ErrorAction SilentlyContinue
}

$exe = Join-Path $OutDir 'openexplorer.exe'
$cli = Join-Path $OutDir 'openexplorer-cli.exe'

Write-Host "PR #$Pr ($($prInfo.title)) -> $OutDir"
Write-Host "  $exe"
if (Test-Path -LiteralPath $cli) {
    Write-Host "  $cli"
}
if ($Run) {
    Start-Process -FilePath $exe
}
