#Requires -Version 7.2
# Both desktop entries share the same worker, model and recovery commands.
[CmdletBinding()]
param(
    [Parameter(ParameterSetName='Build')][string]$Destination,
    [string]$Python = 'python',
    [Parameter(ParameterSetName='Dev', Mandatory)][switch]$Dev
)
$ErrorActionPreference = 'Stop'
$app = Split-Path $PSScriptRoot -Parent
$root = Split-Path $app -Parent
if (!$Dev) {
    $version = (Get-Content -Raw "$app/src-tauri/tauri.conf.json" | ConvertFrom-Json).version
    if (!$Destination) { $Destination = Join-Path $root "release/BA-Treasure-Overlay-v$version-windows-x64" }
    $Destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
    if (Test-Path -LiteralPath $Destination) { throw "Choose a new output directory: $Destination" }
}
$Python = (Get-Command $Python -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source

$oldCargo, $oldRustup, $oldPath = $env:CARGO_HOME, $env:RUSTUP_HOME, $env:PATH
Push-Location $app
try {
    if (Test-Path -LiteralPath "$root/.tools/cargo/bin/cargo.exe") {
        $env:CARGO_HOME = "$root/.tools/cargo"
        $env:RUSTUP_HOME = "$root/.tools/rustup"
        $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
    }
    wasm-pack build exact-odds --target web --out-dir ../desktop-public/exact-odds --locked
    if ($LASTEXITCODE) { throw 'Desktop solver build failed' }
    & "$app/node_modules/.bin/tsc.cmd" --noEmit
    if ($LASTEXITCODE) { throw 'TypeScript check failed' }
    # Cargo emits UTF-8 JSON even in a Windows console using a local code page.
    $encoding = [Console]::OutputEncoding
    try {
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
        $meta = cargo metadata --format-version 1 --no-deps --locked --manifest-path src-tauri/Cargo.toml
        if ($LASTEXITCODE) { throw 'Cannot locate Cargo output' }
        $target = ($meta | ConvertFrom-Json).target_directory
    } finally {
        [Console]::OutputEncoding = $encoding
    }
    # RapidOCR installs the CPU wheel in the build environment. Both wheels
    # own the same onnxruntime package, so assemble the desktop from a
    # separate, pinned DirectML wheel. It includes the CPU provider too.
    $ortVersion = '1.24.3'
    $abi = & $Python -B -c "import sys; print(sys.implementation.cache_tag)"
    if ($LASTEXITCODE) { throw 'Cannot determine the Python ABI' }
    $dependencies = Join-Path $target "onnxruntime-directml-$ortVersion-$abi"
    $ort = Join-Path $dependencies 'onnxruntime'
    $dml = Join-Path $ort 'capi/DirectML.dll'
    if (!(Test-Path -LiteralPath $dml -PathType Leaf)) {
        & $Python -m pip install --disable-pip-version-check --only-binary=:all: --no-deps --no-compile --target $dependencies "onnxruntime-directml==$ortVersion"
        if ($LASTEXITCODE) { throw 'Could not prepare the ONNX Runtime DirectML package' }
    }
    if ((Get-Item -LiteralPath $dml).VersionInfo.ProductVersion -notlike '1.15.4*') {
        throw 'Check the bundled DirectML version and license before packaging'
    }
    if ($Dev) {
        $model = Join-Path $target 'debug/model'
        & $Python -B vision-ml/package_runtime.py $model --dev --directml-runtime $ort
        if ($LASTEXITCODE) { throw 'Debug runtime assembly failed' }
        & "$app/node_modules/.bin/tauri.cmd" dev
        if ($LASTEXITCODE) { throw 'Tauri development session failed' }
        return
    }
    node scripts/build-daily-web.mjs
    if ($LASTEXITCODE) { throw 'Desktop web bundle failed' }
    cargo build --locked --release --manifest-path src-tauri/Cargo.toml --features custom-protocol --bin ba-treasure-overlay
    if ($LASTEXITCODE) { throw 'Tauri build failed' }
    New-Item -ItemType Directory -Path $Destination | Out-Null
    $model = Join-Path $Destination 'model'
    & $Python -B vision-ml/package_runtime.py $model --directml-runtime $ort
    if ($LASTEXITCODE) { throw 'CPU/DirectML runtime assembly failed' }
    Copy-Item -LiteralPath "$target/release/ba-treasure-overlay.exe","$root/LICENSE" -Destination $Destination
    New-Item -ItemType Directory -Path "$Destination/licenses" | Out-Null
    Copy-Item -LiteralPath 'vision-ml/Apache-2.0.txt' -Destination "$Destination/licenses"
    Copy-Item -LiteralPath 'vision-ml/DirectML' -Destination "$Destination/licenses" -Recurse
    Copy-Item -LiteralPath 'vision-ml/日用说明.txt' -Destination "$Destination/README.txt"
    $notices = [IO.File]::ReadAllText("$root/THIRD_PARTY_NOTICES.md")
    $source = "https://github.com/RenaKana/ba-treasure-overlay/blob/v$version/app/"
    [IO.File]::WriteAllText("$Destination/THIRD_PARTY_NOTICES.md", $notices.Replace('](app/', "]($source"))
    & $Python -B vision-ml/check_package.py "$Destination/ba-treasure-overlay.exe"
    if ($LASTEXITCODE) { throw 'Packaged prediction failed' }
    Write-Host "Model-first build: $Destination"
} finally {
    Pop-Location
    $env:CARGO_HOME, $env:RUSTUP_HOME, $env:PATH = $oldCargo, $oldRustup, $oldPath
}
