param(
    [string]$OutDir = "",
    [switch]$RecOnly,
    [switch]$VerifyOnly
)

$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RepoRoot "models\ppocrv5"
}
$ManifestPath = Join-Path $RepoRoot "crates\dmc-ocr\models\manifest.json"
if (-not (Test-Path $ManifestPath)) {
    throw "Manifest not found: $ManifestPath"
}

$Manifest = Get-Content -Raw -Encoding UTF8 $ManifestPath | ConvertFrom-Json
if (-not (Test-Path $OutDir)) {
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
}

function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLowerInvariant()
}

foreach ($entry in $Manifest.files) {
    if ($RecOnly -and $entry.role -eq "det") {
        Write-Host "[skip] $($entry.name) (-RecOnly)"
        continue
    }

    $dest = Join-Path $OutDir $entry.name
    $expected = $entry.sha256.ToLowerInvariant()

    if (Test-Path $dest) {
        $actual = Get-Sha256Hex $dest
        if ($actual -eq $expected) {
            Write-Host "[ok] $($entry.name) (sha256 verified)"
            continue
        }
        if ($VerifyOnly) {
            throw "SHA256 mismatch for $($dest): expected=$expected actual=$actual"
        }
        Write-Warning "Existing $($entry.name) checksum mismatch (actual=$actual), re-downloading..."
    } elseif ($VerifyOnly) {
        throw "Missing model file: $dest"
    }

    $tmp = "$dest.download.tmp"
    Write-Host "[download] $($entry.name) <- $($entry.url)"
    Invoke-WebRequest -Uri $entry.url -OutFile $tmp -UseBasicParsing
    $actual = Get-Sha256Hex $tmp
    if ($actual -ne $expected) {
        Remove-Item -Force $tmp -ErrorAction SilentlyContinue
        throw "SHA256 mismatch after download for $($entry.name): expected=$expected actual=$actual"
    }
    Move-Item -Force $tmp $dest
    Write-Host "[ok] $($entry.name) ($($entry.size) bytes, sha256=$actual)"
}

Write-Host "All PP-OCRv5 model files ready in: $OutDir"
