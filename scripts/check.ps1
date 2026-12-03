param([switch]$Release)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $project
New-Item -ItemType Directory -Force -Path "$project/.local/tmp", "$project/.local/logs" | Out-Null
$env:TEMP = "$project/.local/tmp"
$env:TMP = $env:TEMP
$env:CARGO_TARGET_DIR = "$project/target"
python "$project/scripts/protocol_vectors.py" --check
if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo fmt --all -- --check
if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo clippy --workspace --all-targets -- -D warnings
if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo test --workspace
if ($LASTEXITCODE) { exit $LASTEXITCODE }
if ($Release) {
    cargo build --release --workspace
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    python "$project/scripts/local_smoke.py"
    exit $LASTEXITCODE
}
