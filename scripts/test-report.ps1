# Collects what a test report needs into one Markdown file: the build, the machine, the graphics
# adapters, the settings of the F1 menu and the end of the newest log. Paste the file into the
# "Test report" issue form (docs/testing.md). Nothing is sent anywhere and the game's folder is
# never read. The user name is replaced by <user> in every line.
param(
    # Where to write the report. Default: scarturtlett-report.md in the settings folder.
    [string]$Out = '',
    # Lines taken from the end of the newest log.
    [int]$LogLines = 150,
    # Another settings folder than %LOCALAPPDATA%\scarturtlett (VICTORY_HOME).
    [string]$UserFolder = ''
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $UserFolder) {
    $UserFolder = if ($env:VICTORY_HOME) { $env:VICTORY_HOME } else { Join-Path $env:LOCALAPPDATA 'scarturtlett' }
}
if (-not $Out) { $Out = Join-Path $UserFolder 'scarturtlett-report.md' }

function Hide-User([string]$Text) {
    if (-not $env:USERNAME) { return $Text }
    return $Text -replace [regex]::Escape($env:USERNAME), '<user>'
}

$lines = New-Object System.Collections.Generic.List[string]
function Add-Section([string]$Title, [string[]]$Body) {
    $lines.Add("## $Title")
    $lines.Add('')
    $lines.Add('```text')
    foreach ($line in $Body) { $lines.Add((Hide-User $line)) }
    $lines.Add('```')
    $lines.Add('')
}

# The build: the commit of this checkout, and whether it has local changes.
$commit = (& git -C $repo rev-parse --short=12 HEAD 2>$null)
$dirty = if (& git -C $repo status --porcelain 2>$null) { ' (with local changes)' } else { '' }
$branch = (& git -C $repo rev-parse --abbrev-ref HEAD 2>$null)
Add-Section 'Build' @("commit: $commit$dirty", "branch: $branch")

# The machine.
$os = Get-CimInstance Win32_OperatingSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$ramGb = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)
$pagefile = Get-CimInstance Win32_PageFileUsage | ForEach-Object { "$($_.AllocatedBaseSize) MB" }
$drivers = Get-CimInstance Win32_VideoController | ForEach-Object { "$($_.Name): driver $($_.DriverVersion) ($($_.DriverDate.ToString('yyyy-MM-dd')))" }
Add-Section 'Machine' (@(
    "os: $($os.Caption) build $($os.BuildNumber)",
    "cpu: $($cpu.Name.Trim())",
    "ram: $ramGb GB",
    "page file: $($pagefile -join ', ')"
) + $drivers)

# The adapters as the runtime sees them (memory budgets, features).
$probe = $null
foreach ($profile in 'release', 'diag', 'debug') {
    $exe = Join-Path $repo "target\$profile\scarturtlett-bench.exe"
    if (Test-Path $exe) { $probe = & $exe probe 2>&1 | ForEach-Object { "$_" }; break }
}
if (-not $probe) { $probe = @('scarturtlett-bench.exe not built: run `cargo build --release` first') }
Add-Section 'Adapters (scarturtlett-bench probe)' $probe

# The settings the F1 menu saved.
$settings = Join-Path $UserFolder 'scarturtlett-settings.txt'
$settingsBody = if (Test-Path $settings) { Get-Content $settings } else { @('(no settings file: defaults)') }
Add-Section 'Settings (scarturtlett-settings.txt)' $settingsBody

# The end of the newest log of `play`.
$logs = Join-Path $UserFolder 'logs'
$newest = if (Test-Path $logs) { Get-ChildItem $logs -Filter 'play-*.log' | Sort-Object LastWriteTime -Descending | Select-Object -First 1 }
if ($newest) {
    Add-Section "Log ($($newest.Name), last $LogLines lines)" (Get-Content $newest.FullName -Tail $LogLines)
} else {
    Add-Section 'Log' @("(no play-*.log in $logs)")
}

$utf8 = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllLines($Out, $lines, $utf8)
Write-Host "Report written to $Out"
Write-Host 'Read it before you paste it: remove anything you do not want to be public.'
