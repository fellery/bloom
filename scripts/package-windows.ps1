# Builds the full Windows release locally and packs it into the same
# bloom-windows-x86_64-setup.exe the release workflow publishes, for testing
# the installer without waiting on CI. Run setup-av.ps1 and setup-heif.ps1
# once first; they fill vendor/ with FFmpeg, LLVM and vcpkg.
#
#   powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1
#
# Output lands in target\package: the setup program, plus dist\ holding the
# same files as the portable zip.

$ErrorActionPreference = "Stop"

$RepoRoot  = Resolve-Path (Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) "..")
$Vendor    = Join-Path $RepoRoot "vendor"
$OutDir    = Join-Path $RepoRoot "target\package"
$Dist      = Join-Path $OutDir "dist"
$Setup     = Join-Path $OutDir "bloom-windows-x86_64-setup.exe"

$env:FFMPEG_DIR    = Join-Path $Vendor "ffmpeg"
$env:LIBCLANG_PATH = Join-Path $Vendor "llvm"
$env:VCPKG_ROOT    = Join-Path $Vendor "vcpkg"
foreach ($dir in @($env:FFMPEG_DIR, $env:LIBCLANG_PATH, $env:VCPKG_ROOT)) {
    if (-not (Test-Path $dir)) { throw "$dir is missing; run scripts\setup-av.ps1 and scripts\setup-heif.ps1 first" }
}

Push-Location $RepoRoot
try {
    cargo build --release --features heif,av
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    if (Test-Path $Dist) { Remove-Item $Dist -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $Dist | Out-Null
    Copy-Item target\release\bloom.exe -Destination $Dist
    Copy-Item (Join-Path $env:FFMPEG_DIR "bin\*.dll") -Destination $Dist

    # Same call as release.yml: cargo run waits for the windowless setup
    # program and passes on its exit code.
    cargo run --release --features heif,av --bin bloom-setup -- --pack $Dist $Setup
    if ($LASTEXITCODE -ne 0) { throw "packing the setup program failed" }
} finally {
    Pop-Location
}

Write-Host "Setup program: $Setup"
