param(
    [string]$Out = "dist",
    [switch]$Vulkan,
    [string]$VulkanSdk = $env:VULKAN_SDK
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$output = if ([System.IO.Path]::IsPathRooted($Out)) {
    [System.IO.Path]::GetFullPath($Out)
} else {
    [System.IO.Path]::GetFullPath((Join-Path $root $Out))
}
$cargoTargetDir = (& cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
if (-not $cargoTargetDir) {
    $cargoTargetDir = Join-Path $root "target"
}
$releaseDir = [System.IO.Path]::GetFullPath((Join-Path $cargoTargetDir "release"))
$normalizedOutput = $output.TrimEnd('\', '/')
if ($normalizedOutput -in @($root, $releaseDir, ([System.IO.Path]::GetPathRoot($output)).TrimEnd('\', '/'))) {
    throw "Choose a package output directory separate from the project root and build output"
}

# llama.cpp is compiled from source during the build. It needs CMake and
# libclang (bindgen); neither is part of the shipped executable.
if (-not $env:LIBCLANG_PATH) {
    $candidates = New-Object System.Collections.Generic.List[string]
    $candidates.Add((Join-Path $env:APPDATA "Python\Python312\site-packages\clang\native"))
    $candidates.Add((Join-Path $env:LOCALAPPDATA "Programs\Python\Python312\Lib\site-packages\clang\native"))
    Get-ChildItem -Path (Join-Path $env:APPDATA "Python") -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { $candidates.Add((Join-Path $_.FullName "site-packages\clang\native")) }
    foreach ($candidate in $candidates) {
        if (Test-Path (Join-Path $candidate "libclang.dll")) {
            $env:LIBCLANG_PATH = $candidate
            break
        }
    }
}
if (-not $env:LIBCLANG_PATH) {
    throw "LIBCLANG_PATH is required to build llama.cpp bindings (pip install libclang)"
}
if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) {
    throw "cmake is required to build llama.cpp bindings"
}
# Native dependencies (sherpa-onnx, llama.cpp) use the static MSVC runtime.
# Keep both sides aligned; .cargo/config.toml carries the same defaults, but
# explicit env values win over a stale shell environment.
$env:RUSTFLAGS = "-C target-feature=+crt-static"
$env:CMAKE_MSVC_RUNTIME_LIBRARY = "MultiThreaded"
$env:CARGO_NET_GIT_FETCH_WITH_CLI = "true"
$longPaths = git config --global --get core.longpaths 2>$null
if ($longPaths -ne "true") {
    throw "run 'git config --global core.longpaths true' before building the llama.cpp dependency"
}

# Git for Windows ships its own `link` utility, which shadows MSVC's linker
# when this script is launched from Git Bash.
$linker = Get-Command link.exe -ErrorAction SilentlyContinue
if (-not $linker -or $linker.Source -notmatch "MSVC") {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $install = & $vswhere -latest -products * -property installationPath
        $msvc = Get-ChildItem (Join-Path $install "VC\Tools\MSVC") -Directory -ErrorAction SilentlyContinue |
            Sort-Object Name -Descending | Select-Object -First 1
        if ($msvc) {
            $env:PATH = (Join-Path $msvc.FullName "bin\Hostx64\x64") + ";" + $env:PATH
        }
    }
}

# Verify sherpa-onnx static archive checksum before building
$sherpaArchiveName = "sherpa-onnx-v2.0.1-win-x64-static-MT-Release-lib.tar.bz2"
$sherpaExpectedSha = "23e7b986b197eda0bbc47ff3d7d5c87afd6ef2b9077214ba26b0f1ec52ef0e66"
$sherpaUrl = "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.1/$sherpaArchiveName"

if (-not $env:SHERPA_ONNX_ARCHIVE_DIR) {
    $prebuiltDir = Join-Path $root "target\sherpa-onnx-prebuilt"
    $cachedArchive = Join-Path $prebuiltDir $sherpaArchiveName
    $verifyDir = Join-Path $root "target\sherpa-cache"
    $verifyArchive = Join-Path $verifyDir $sherpaArchiveName

    if (Test-Path $cachedArchive) {
        $actual = (Get-FileHash -Path $cachedArchive -Algorithm SHA256).Hash.ToLower()
        if ($actual -ne $sherpaExpectedSha) {
            throw "SHA-256 mismatch for cached $($cachedArchive): expected $sherpaExpectedSha, got $actual"
        }
        $env:SHERPA_ONNX_ARCHIVE_DIR = $prebuiltDir
    }
    else {
        New-Item -ItemType Directory -Path $verifyDir -Force | Out-Null
        if (-not (Test-Path $verifyArchive)) {
            Write-Output "Downloading and verifying $sherpaArchiveName..."
            Invoke-WebRequest -Uri $sherpaUrl -OutFile $verifyArchive
        }
        $actual = (Get-FileHash -Path $verifyArchive -Algorithm SHA256).Hash.ToLower()
        if ($actual -ne $sherpaExpectedSha) {
            Remove-Item $verifyArchive -Force -ErrorAction SilentlyContinue
            throw "SHA-256 mismatch for $($verifyArchive): expected $sherpaExpectedSha, got $actual"
        }
        $env:SHERPA_ONNX_ARCHIVE_DIR = $verifyDir
    }
}

$buildArgs = @("build", "--release", "--locked")
if ($Vulkan) {
    if (-not $VulkanSdk -or -not (Test-Path (Join-Path $VulkanSdk "Bin\glslc.exe"))) {
        throw "Vulkan SDK is required; pass -VulkanSdk or set VULKAN_SDK"
    }
    $env:VULKAN_SDK = $VulkanSdk
    $env:PATH = (Join-Path $VulkanSdk "Bin") + ";" + $env:PATH
    $buildArgs += @("--features", "vulkan")
}

Push-Location $root
try {
    cargo @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }

    $exe = Join-Path $releaseDir "timf.exe"
    if (!(Test-Path $exe)) { throw "missing $exe" }

    [System.IO.Directory]::CreateDirectory($output) | Out-Null
    $docs = @("THIRD_PARTY_NOTICES.md", "LICENSE", "LICENSE-MIT", "LICENSE-APACHE")
    foreach ($name in @("timf.exe", "SHA256SUMS.txt") + $docs) {
        $item = Get-Item -LiteralPath (Join-Path $output $name) -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.PSIsContainer -or ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint))) {
            throw "Package output collides with an existing directory or link: $($item.FullName)"
        }
    }

    # Only replace files this package owns. Models are downloaded on first use.
    Copy-Item -LiteralPath $exe -Destination (Join-Path $output "timf.exe") -Force
    foreach ($doc in $docs) {
        $srcPath = Join-Path $root $doc
        if (Test-Path -LiteralPath $srcPath) {
            Copy-Item -LiteralPath $srcPath -Destination (Join-Path $output $doc) -Force
        }
    }

    $sumLines = New-Object System.Collections.Generic.List[string]
    foreach ($fileName in @("timf.exe") + $docs) {
        $targetFile = Join-Path $output $fileName
        if (Test-Path -LiteralPath $targetFile) {
            $hash = (Get-FileHash -LiteralPath $targetFile -Algorithm SHA256).Hash.ToLower()
            $sumLines.Add("$hash  $fileName")
        }
    }
    $sumLines | Out-File -LiteralPath (Join-Path $output "SHA256SUMS.txt") -Encoding ascii

    $file = Get-Item -LiteralPath (Join-Path $output "timf.exe")
    Write-Output ("executable: " + $file.FullName + " (" + [math]::Round($file.Length / 1MB, 1) + " MB)")
}
finally {
    Pop-Location
}
