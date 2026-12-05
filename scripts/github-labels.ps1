# Creates or updates the repository's labels from .github/labels.json (docs/triage.md says what
# each is for). Labels that are not in the file are left alone. Without -Apply it only prints
# what it would do. Needs a token with the "issues: write" permission in $env:GITHUB_TOKEN.
param(
    # owner/name of the repository on GitHub.
    [Parameter(Mandatory)][string]$Repo,
    [switch]$Apply
)
$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$wanted = Get-Content (Join-Path $PSScriptRoot '..\.github\labels.json') -Raw | ConvertFrom-Json
$headers = @{ Accept = 'application/vnd.github+json'; 'User-Agent' = 'scarturtlett-scripts' }
if ($env:GITHUB_TOKEN) { $headers.Authorization = "Bearer $env:GITHUB_TOKEN" }
elseif ($Apply) { throw 'Set $env:GITHUB_TOKEN to a token that may write issues.' }

$existing = @{}
for ($page = 1; ; $page++) {
    # (Windows PowerShell hands a JSON array over as one object: the pipe takes it apart.)
    $batch = @((Invoke-RestMethod -Headers $headers -Uri "https://api.github.com/repos/$Repo/labels?per_page=100&page=$page") | ForEach-Object { $_ })
    foreach ($label in $batch) { $existing[$label.name] = $label }
    if ($batch.Count -lt 100) { break }
}

foreach ($label in $wanted) {
    $body = @{ name = $label.name; color = $label.color; description = $label.description } | ConvertTo-Json
    $bytes = [Text.Encoding]::UTF8.GetBytes($body)
    $now = $existing[$label.name]
    if (-not $now) {
        Write-Host "create  $($label.name)"
        if ($Apply) { Invoke-RestMethod -Method Post -Headers $headers -ContentType 'application/json' -Body $bytes -Uri "https://api.github.com/repos/$Repo/labels" | Out-Null }
    } elseif ($now.color -ne $label.color -or $now.description -ne $label.description) {
        Write-Host "update  $($label.name)"
        $name = [uri]::EscapeDataString($label.name)
        if ($Apply) { Invoke-RestMethod -Method Patch -Headers $headers -ContentType 'application/json' -Body $bytes -Uri "https://api.github.com/repos/$Repo/labels/$name" | Out-Null }
    }
}
if (-not $Apply) { Write-Host 'Nothing was changed: run again with -Apply.' }
