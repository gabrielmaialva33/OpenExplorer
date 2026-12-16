<#
Captures the app headless with settings of its own, never the maintainer's.

The app reads its settings, accounts and history from %APPDATA%\OpenExplorer and
%LOCALAPPDATA%\OpenExplorer. A plain `openexplorer.exe --scene ... --snap` therefore shows the
maintainer's real accounts and e-mails, follows the theme saved in their settings (Rune's
`--theme` only sets the system's appearance), and a scripted run writes to their history. This
script points both folders at a new empty one holding only the theme, runs the exe, and deletes
the folder. A local pane still lists the real disk (the Desktop): crop it, or use a scene with
mock content, before a picture goes into a pull request.

    pwsh tools/snap.ps1 -Theme Dark --scene accounts --snap out.png --size 1280x800 --scale 1 --settle
    pwsh tools/snap.ps1 -Theme Light -Exe target\debug\openexplorer.exe --window batch-rename --scene ... --snap b.png

Every argument after the named ones goes to the exe unchanged. Debug builds with `snap-tooling`
only (`mbx build -p openexplorer --features snap-tooling`): default/release builds omit Rune's
tooling (--scene, --snap, --script).
#>
param(
    [ValidateSet('Light', 'Dark')] [string] $Theme = 'Light',
    [string] $Exe = 'target\debug\openexplorer.exe',
    [Parameter(ValueFromRemainingArguments)] [string[]] $Rest
)
$ErrorActionPreference = 'Stop'
if (-not (Test-Path $Exe)) { throw "No $Exe here: build first (mbx build -p openexplorer --features snap-tooling)." }
$home_ = Join-Path ([IO.Path]::GetTempPath()) ("oe-snap-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$config = Join-Path $home_ 'OpenExplorer'
New-Item -ItemType Directory -Force $config | Out-Null
Set-Content -LiteralPath (Join-Path $config 'settings.json') -Value "{`"theme`": `"$Theme`"}" -Encoding utf8NoBOM
$errFile = Join-Path $home_ 'snap-stderr.log'
$saved = @{ APPDATA = $env:APPDATA; LOCALAPPDATA = $env:LOCALAPPDATA }
try {
    $env:APPDATA = $home_
    $env:LOCALAPPDATA = $home_
    & $Exe @Rest --theme $Theme.ToLower() 2> $errFile
    $code = $LASTEXITCODE
    if (Test-Path $errFile) {
        $errText = Get-Content -LiteralPath $errFile -Raw -ErrorAction SilentlyContinue
        if ($errText) {
            [Console]::Error.Write($errText)
            if ($code -ne 0 -and $errText -match 'has no agent tooling') {
                throw "This $Exe lacks headless snap tooling. Rebuild with: mbx build -p openexplorer --features snap-tooling"
            }
        }
    }
} finally {
    $env:APPDATA = $saved.APPDATA
    $env:LOCALAPPDATA = $saved.LOCALAPPDATA
    Remove-Item -Recurse -Force -LiteralPath $home_ -ErrorAction SilentlyContinue
}
exit $code
