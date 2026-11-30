$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$cargoHome = $env:CARGO_HOME ?? (Join-Path $env:USERPROFILE '.cargo')
$rustupHome = $env:RUSTUP_HOME ?? (Join-Path $env:USERPROFILE '.rustup')
$previous = $env:CARGO_ENCODED_RUSTFLAGS
$separator = [char]31

Push-Location -LiteralPath $root
try {
    [string[]]$flags = @()
    if ($previous) { $flags = $previous.Split($separator) }
    elseif ($env:RUSTFLAGS) { $flags = $env:RUSTFLAGS -split '\s+' | Where-Object { $_ } }
    foreach ($mapping in @(
        "$env:USERPROFILE=/user", "$cargoHome=/cargo", "$rustupHome=/rustup", "$root=/glosyn"
    )) {
        $flags += "--remap-path-prefix=$mapping"
    }
    $flags += '-Clink-arg=/PDBALTPATH:%_PDB%'
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join $separator
    cargo build --release --locked --target-dir target
    if ($LASTEXITCODE -ne 0) { throw "Windows Release build failed ($LASTEXITCODE)" }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $previous
    Pop-Location
}
