#Requires -Version 5.1
<#
.SYNOPSIS
    w2w cross-platform release packager (relative paths only + privacy gate).

.DESCRIPTION
    Collects built artifacts from standard relative workspace output directories
    and assembles standardized release archives into dist/<Version>/:
      - Windows x86_64: w2w-<Version>-windows-x86_64.zip
      - Linux x86_64:   w2w-<Version>-linux-x86_64.tar.gz
      - macOS:          w2w-<Version>-macos-<arch>.tar.gz / .dmg
                        (or w2w-<Version>-macos-source-bundle.tar.gz with w2w.app template when built on non-macOS hosts)
      - Android:        w2w-<Version>-android-universal.apk
      - iOS / iPadOS:   w2w-<Version>-ios-source-bundle.tar.gz (XcodeGen + SwiftPM W2wCoreKit + ReplayKit kit; or prebuilt .ipa)
      - Metadata:       SHA256SUMS.txt and RELEASE_NOTES.md

    Automatically scans every staging and output directory to ensure zero
    private keys, keystores, .env files, .cache directories, or local logs leak.

.EXAMPLE
    pwsh -File packaging/package-release.ps1 -Version v1.0.0
    powershell -ExecutionPolicy Bypass -File packaging/package-release.ps1 -Version v1.0.0 -Strict
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $false)]
    [ValidatePattern('^v\d+\.\d+\.\d+([-.][A-Za-z0-9.]+)?$')]
    [string]$Version = "v1.0.0",

    [Parameter(Mandatory = $false)]
    [string]$OutDir = "dist",

    [Parameter(Mandatory = $false)]
    [string]$WindowsBinDir = "",

    [Parameter(Mandatory = $false)]
    [string]$LinuxBinDir = "",

    [Parameter(Mandatory = $false)]
    [string]$MacOSBinDir = "",

    [Parameter(Mandatory = $false)]
    [string]$AndroidApk = "",

    [Parameter(Mandatory = $false)]
    [switch]$Strict
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Resolve repository root dynamically from script location (no hardcoded absolute paths)
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$ReleaseOutDir = if ([System.IO.Path]::IsPathRooted($OutDir)) {
    Join-Path $OutDir $Version
} else {
    Join-Path (Join-Path $RepoRoot $OutDir) $Version
}

$SemVer = $Version.TrimStart("v")
$TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("w2w-release-" + [System.Guid]::NewGuid().ToString("N"))

$ForbiddenNamePatterns = @(
    ".env",
    ".env.*",
    "*.key",
    "*.pem",
    "*.p12",
    "*.pfx",
    "*.crt",
    "*.cer",
    "*.jks",
    "*.keystore",
    "*.mobileprovision",
    "*.p8",
    "key.properties",
    "keystore.properties",
    "signing.properties",
    "local.properties",
    "*.secret",
    "*.token",
    "netcheck-results*.json",
    "netcheck-results*.csv",
    "*.log"
)
$ForbiddenDirNames = @(".cache", "secrets", "credentials")
$AllowedFileNames = @(".env.example")

function Assert-PrivacyClean {
    param(
        [Parameter(Mandatory = $true)]
        [string]$DirectoryPath,
        [Parameter(Mandatory = $true)]
        [string]$Label
    )

    if (-not (Test-Path $DirectoryPath)) {
        return
    }

    $violations = New-Object System.Collections.Generic.List[string]
    Get-ChildItem -Path $DirectoryPath -Recurse -Force | ForEach-Object {
        $item = $_
        if ($item.PSIsContainer) {
            if ($ForbiddenDirNames -contains $item.Name) {
                $violations.Add($item.FullName)
            }
            return
        }

        if ($AllowedFileNames -contains $item.Name) {
            return
        }

        foreach ($pattern in $ForbiddenNamePatterns) {
            if ($item.Name -like $pattern) {
                $violations.Add($item.FullName)
                break
            }
        }
    }

    if ($violations.Count -gt 0) {
        Write-Error ("Privacy gate FAILED for [{0}]. Forbidden files detected:`n - {1}" -f $Label, ($violations -join "`n - "))
        exit 1
    }
}

function Copy-CommonDocs {
    param([string]$DestDir)

    $docCandidates = @(
        @{ Name = "README.md"; Paths = @((Join-Path $RepoRoot "README.md")) },
        @{ Name = "LICENSE"; Paths = @((Join-Path $RepoRoot "LICENSE")) }
    )

    foreach ($doc in $docCandidates) {
        foreach ($candidate in $doc.Paths) {
            if (Test-Path $candidate) {
                Copy-Item -Path $candidate -Destination (Join-Path $DestDir $doc.Name) -Force
                break
            }
        }
    }
}

function Find-FirstExistingFile {
    param([string[]]$Candidates)
    foreach ($c in $Candidates) {
        if (-not [string]::IsNullOrWhiteSpace($c) -and (Test-Path $c -PathType Leaf)) {
            return $c
        }
    }
    return $null
}

function Create-TarGz {
    param(
        [Parameter(Mandatory = $true)]
        [string]$SourceDir,
        [Parameter(Mandatory = $true)]
        [string]$ArchivePath
    )

    $tarCmd = Get-Command "tar" -ErrorAction SilentlyContinue
    if (-not $tarCmd) {
        throw "Required tool 'tar' not found in PATH."
    }

    if (Test-Path $ArchivePath) {
        Remove-Item -Path $ArchivePath -Force
    }

    & $tarCmd.Source -C $SourceDir -czf $ArchivePath "."
    if ($LASTEXITCODE -ne 0) {
        throw "tar failed with exit code $LASTEXITCODE while creating $ArchivePath"
    }
}

function Write-Utf8NoBomLF {
    param(
        [string]$Path,
        [string]$Content
    )
    $normalized = $Content -replace "`r`n", "`n"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $normalized, $utf8NoBom)
}

function Format-FileSize {
    param([long]$Bytes)
    if ($Bytes -ge 1MB) {
        return ("{0:N2} MB" -f ($Bytes / 1MB))
    } elseif ($Bytes -ge 1KB) {
        return ("{0:N1} KB" -f ($Bytes / 1KB))
    }
    return ("{0} B" -f $Bytes)
}

$ProducedArtifacts = New-Object System.Collections.Generic.List[hashtable]
$MissingPlatforms = New-Object System.Collections.Generic.List[string]

try {
    Write-Host "==================================================================" -ForegroundColor Cyan
    Write-Host " w2w Cross-Platform Release Packager ($Version)" -ForegroundColor Cyan
    Write-Host "==================================================================" -ForegroundColor Cyan

    # 1. Pre-flight repository hygiene and privacy scan
    $hygieneScript = Join-Path $PSScriptRoot "check-hygiene.py"
    $pythonCmd = Get-Command "python" -ErrorAction SilentlyContinue
    if (-not $pythonCmd) { $pythonCmd = Get-Command "python3" -ErrorAction SilentlyContinue }
    if ($pythonCmd -and (Test-Path $hygieneScript)) {
        Write-Host "[1/7] Running repository hygiene & privacy scan..." -ForegroundColor Yellow
        & $pythonCmd.Source $hygieneScript --repo-root $RepoRoot
        if ($LASTEXITCODE -ne 0) {
            throw "Repository hygiene check failed. Fix reported issues before packaging."
        }
    } else {
        Write-Host "[1/7] Python not found; using built-in PowerShell privacy gate." -ForegroundColor Yellow
    }

    New-Item -ItemType Directory -Path $ReleaseOutDir -Force | Out-Null
    New-Item -ItemType Directory -Path $TempRoot -Force | Out-Null

    # 2. Windows x86_64 -> w2w-<Version>-windows-x86_64.zip
    Write-Host "[2/7] Packaging Windows x86_64..." -ForegroundColor Yellow
    $winSearchDirs = @()
    if (-not [string]::IsNullOrWhiteSpace($WindowsBinDir)) { $winSearchDirs += $WindowsBinDir }
    if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        $winSearchDirs += @(
            (Join-Path $env:CARGO_TARGET_DIR "release"),
            (Join-Path $env:CARGO_TARGET_DIR "x86_64-pc-windows-msvc\release"),
            (Join-Path $env:CARGO_TARGET_DIR "x86_64-pc-windows-gnu\release")
        )
    }
    $winSearchDirs += @(
        (Join-Path $RepoRoot "target\release"),
        (Join-Path $RepoRoot "target\x86_64-pc-windows-msvc\release"),
        (Join-Path $RepoRoot "target\x86_64-pc-windows-gnu\release"),
        (Join-Path $RepoRoot "dist\staging\windows")
    )

    $winDesktop = Find-FirstExistingFile ($winSearchDirs | ForEach-Object { Join-Path $_ "w2w-desktop.exe" })
    $winNetcheck = Find-FirstExistingFile ($winSearchDirs | ForEach-Object { Join-Path $_ "w2w-netcheck.exe" })

    if ($winDesktop -or $winNetcheck) {
        $winStage = Join-Path $TempRoot "windows-x86_64"
        $winRootFolder = Join-Path $winStage ("w2w-" + $Version + "-windows-x86_64")
        New-Item -ItemType Directory -Path $winRootFolder -Force | Out-Null

        if ($winDesktop) { Copy-Item -Path $winDesktop -Destination (Join-Path $winRootFolder "w2w-desktop.exe") -Force }
        if ($winNetcheck) { Copy-Item -Path $winNetcheck -Destination (Join-Path $winRootFolder "w2w-netcheck.exe") -Force }
        Copy-CommonDocs -DestDir $winRootFolder

        Assert-PrivacyClean -DirectoryPath $winStage -Label "windows-x86_64"

        $winZipName = "w2w-$Version-windows-x86_64.zip"
        $winZipPath = Join-Path $ReleaseOutDir $winZipName
        if (Test-Path $winZipPath) { Remove-Item -Path $winZipPath -Force }
        Compress-Archive -Path (Join-Path $winRootFolder "*") -DestinationPath $winZipPath -CompressionLevel Optimal

        $ProducedArtifacts.Add(@{
            Platform = "Windows (x86_64)"
            FileName = $winZipName
            Path     = $winZipPath
            Note     = "w2w-desktop.exe, w2w-netcheck.exe, README.md, LICENSE"
        })
        Write-Host "  [OK] Created $winZipName" -ForegroundColor Green
    } else {
        $MissingPlatforms.Add("Windows x86_64 (run: cargo build --release -p w2w-desktop -p w2w-netcheck)")
        Write-Host "  [SKIP] Windows binaries not found. Run 'cargo build --release -p w2w-desktop -p w2w-netcheck' first." -ForegroundColor DarkYellow
    }

    # 3. Linux x86_64 -> w2w-<Version>-linux-x86_64.tar.gz
    Write-Host "[3/7] Packaging Linux x86_64..." -ForegroundColor Yellow
    $linuxSearchDirs = @()
    if (-not [string]::IsNullOrWhiteSpace($LinuxBinDir)) { $linuxSearchDirs += $LinuxBinDir }
    if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        $linuxSearchDirs += @(
            (Join-Path $env:CARGO_TARGET_DIR "x86_64-unknown-linux-gnu\release"),
            (Join-Path $env:CARGO_TARGET_DIR "x86_64-unknown-linux-musl\release")
        )
    }
    $linuxSearchDirs += @(
        (Join-Path $RepoRoot "target\x86_64-unknown-linux-gnu\release"),
        (Join-Path $RepoRoot "target\x86_64-unknown-linux-musl\release"),
        (Join-Path $RepoRoot "dist\staging\linux")
    )

    $linuxDesktop = Find-FirstExistingFile ($linuxSearchDirs | ForEach-Object { Join-Path $_ "w2w-desktop" })
    $linuxNetcheck = Find-FirstExistingFile ($linuxSearchDirs | ForEach-Object { Join-Path $_ "w2w-netcheck" })

    if ($linuxDesktop -or $linuxNetcheck) {
        $linuxStage = Join-Path $TempRoot "linux-x86_64"
        $linuxRootFolder = Join-Path $linuxStage ("w2w-" + $Version + "-linux-x86_64")
        New-Item -ItemType Directory -Path $linuxRootFolder -Force | Out-Null

        if ($linuxDesktop) { Copy-Item -Path $linuxDesktop -Destination (Join-Path $linuxRootFolder "w2w-desktop") -Force }
        if ($linuxNetcheck) { Copy-Item -Path $linuxNetcheck -Destination (Join-Path $linuxRootFolder "w2w-netcheck") -Force }

        $linuxDesktopFile = Join-Path $RepoRoot "packaging\linux\w2w.desktop"
        $linuxInstallSh = Join-Path $RepoRoot "packaging\linux\install.sh"
        if (Test-Path $linuxDesktopFile) { Copy-Item -Path $linuxDesktopFile -Destination (Join-Path $linuxRootFolder "w2w.desktop") -Force }
        if (Test-Path $linuxInstallSh) { Copy-Item -Path $linuxInstallSh -Destination (Join-Path $linuxRootFolder "install.sh") -Force }
        $linuxIconsDir = Join-Path $linuxRootFolder "icons"
        foreach ($iconName in @("w2w-icon-256.png", "w2w-icon-512.png")) {
            $iconSrc = Join-Path $RepoRoot ("assets\icons\" + $iconName)
            if (Test-Path $iconSrc) {
                New-Item -ItemType Directory -Path $linuxIconsDir -Force | Out-Null
                Copy-Item -Path $iconSrc -Destination (Join-Path $linuxIconsDir $iconName) -Force
            }
        }
        Copy-CommonDocs -DestDir $linuxRootFolder

        Assert-PrivacyClean -DirectoryPath $linuxStage -Label "linux-x86_64"

        $linuxTarName = "w2w-$Version-linux-x86_64.tar.gz"
        $linuxTarPath = Join-Path $ReleaseOutDir $linuxTarName
        Create-TarGz -SourceDir $linuxStage -ArchivePath $linuxTarPath

        $ProducedArtifacts.Add(@{
            Platform = "Linux (x86_64)"
            FileName = $linuxTarName
            Path     = $linuxTarPath
            Note     = "w2w-desktop, w2w-netcheck, w2w.desktop, install.sh, README.md, LICENSE"
        })
        Write-Host "  [OK] Created $linuxTarName" -ForegroundColor Green
    } else {
        $MissingPlatforms.Add("Linux x86_64 (build on Linux/WSL or GitHub Actions ubuntu-latest)")
        Write-Host "  [SKIP] Linux binaries not found (place in dist/staging/linux/ or build via CI ubuntu-latest)." -ForegroundColor DarkYellow
    }

    # 4. macOS -> prebuilt archive, compiled .app bundle, or standardized source bundle template
    Write-Host "[4/7] Packaging macOS bundle..." -ForegroundColor Yellow
    $macPrebuilt = @()
    $macStagingDir = Join-Path $RepoRoot "dist\staging\macos"
    if (Test-Path $macStagingDir) {
        $macPrebuilt = @(Get-ChildItem -Path $macStagingDir -File | Where-Object {
            $_.Name -like "*.dmg" -or $_.Name -like "*.tar.gz"
        })
    }

    $macBinCandidates = @()
    if (-not [string]::IsNullOrWhiteSpace($MacOSBinDir)) { $macBinCandidates += $MacOSBinDir }
    $macBinCandidates += @(
        (Join-Path $RepoRoot "target\aarch64-apple-darwin\release"),
        (Join-Path $RepoRoot "target\x86_64-apple-darwin\release"),
        $macStagingDir
    )
    $macDesktopBin = Find-FirstExistingFile ($macBinCandidates | ForEach-Object { Join-Path $_ "w2w-desktop" })
    $macNetcheckBin = Find-FirstExistingFile ($macBinCandidates | ForEach-Object { Join-Path $_ "w2w-netcheck" })

    if ($macPrebuilt.Count -gt 0) {
        Assert-PrivacyClean -DirectoryPath $macStagingDir -Label "macos-prebuilt"
        foreach ($f in $macPrebuilt) {
            $dest = Join-Path $ReleaseOutDir $f.Name
            Copy-Item -Path $f.FullName -Destination $dest -Force
            $ProducedArtifacts.Add(@{
                Platform = "macOS"
                FileName = $f.Name
                Path     = $dest
                Note     = "Prebuilt macOS .app / .dmg release package"
            })
            Write-Host "  [OK] Collected $($f.Name)" -ForegroundColor Green
        }
    } elseif ($macDesktopBin) {
        $macStage = Join-Path $TempRoot "macos-bundle"
        $appContents = Join-Path $macStage "w2w.app\Contents"
        $appMacOS = Join-Path $appContents "MacOS"
        $appRes = Join-Path $appContents "Resources"
        New-Item -ItemType Directory -Path $appMacOS, $appRes -Force | Out-Null

        $plistContent = (Get-Content -Path (Join-Path $RepoRoot "packaging\macos\Info.plist") -Raw) -replace "<string>1\.0\.0</string>", "<string>$SemVer</string>"
        Write-Utf8NoBomLF -Path (Join-Path $appContents "Info.plist") -Content $plistContent
        Write-Utf8NoBomLF -Path (Join-Path $appContents "PkgInfo") -Content "APPL????"

        Copy-Item -Path $macDesktopBin -Destination (Join-Path $appMacOS "w2w-desktop") -Force
        if ($macNetcheckBin) {
            Copy-Item -Path $macNetcheckBin -Destination (Join-Path $appMacOS "w2w-netcheck") -Force
        }
        $macIcns = Join-Path $RepoRoot "assets\icons\w2w.icns"
        if (Test-Path $macIcns) {
            Copy-Item -Path $macIcns -Destination (Join-Path $appRes "w2w.icns") -Force
        }
        Copy-CommonDocs -DestDir $appRes
        Copy-CommonDocs -DestDir $macStage

        Assert-PrivacyClean -DirectoryPath $macStage -Label "macos-bundle"

        $macTarName = "w2w-$Version-macos-universal.tar.gz"
        $macTarPath = Join-Path $ReleaseOutDir $macTarName
        Create-TarGz -SourceDir $macStage -ArchivePath $macTarPath

        $ProducedArtifacts.Add(@{
            Platform = "macOS"
            FileName = $macTarName
            Path     = $macTarPath
            Note     = "Complete w2w.app bundle with Info.plist and compiled binaries"
        })
        Write-Host "  [OK] Created $macTarName" -ForegroundColor Green
    } else {
        # Assemble standardized macOS .app template and packaging scripts on non-macOS hosts
        $macTplStage = Join-Path $TempRoot "macos-source-bundle"
        $tplRoot = Join-Path $macTplStage ("w2w-" + $Version + "-macos-source-bundle")
        $appContents = Join-Path $tplRoot "w2w.app\Contents"
        $appMacOS = Join-Path $appContents "MacOS"
        $appRes = Join-Path $appContents "Resources"
        $pkgScriptsDir = Join-Path $tplRoot "packaging\macos"
        New-Item -ItemType Directory -Path $appMacOS, $appRes, $pkgScriptsDir -Force | Out-Null

        $plistContent = (Get-Content -Path (Join-Path $RepoRoot "packaging\macos\Info.plist") -Raw) -replace "<string>1\.0\.0</string>", "<string>$SemVer</string>"
        Write-Utf8NoBomLF -Path (Join-Path $appContents "Info.plist") -Content $plistContent
        Write-Utf8NoBomLF -Path (Join-Path $appContents "PkgInfo") -Content "APPL????"

        Copy-Item -Path (Join-Path $RepoRoot "packaging\macos\Info.plist") -Destination (Join-Path $pkgScriptsDir "Info.plist") -Force
        Copy-Item -Path (Join-Path $RepoRoot "packaging\macos\package-macos.sh") -Destination (Join-Path $pkgScriptsDir "package-macos.sh") -Force
        if (Test-Path (Join-Path $RepoRoot "packaging\macos\build-dmg.sh")) {
            Copy-Item -Path (Join-Path $RepoRoot "packaging\macos\build-dmg.sh") -Destination (Join-Path $pkgScriptsDir "build-dmg.sh") -Force
        }
        $macIcns = Join-Path $RepoRoot "assets\icons\w2w.icns"
        if (Test-Path $macIcns) {
            Copy-Item -Path $macIcns -Destination (Join-Path $appRes "w2w.icns") -Force
        }
        Copy-CommonDocs -DestDir $appRes
        Copy-CommonDocs -DestDir $tplRoot

        $buildGuide = @"
w2w macOS Bundle Template & Packaging Kit ($Version)
====================================================

This archive contains the standardized w2w.app skeleton, Info.plist (including
NSScreenCaptureUsageDescription, NSLocalNetworkUsageDescription, and
NSAccessibilityUsageDescription), and macOS packaging scripts.

To build the runnable macOS .app and .dmg on Apple Silicon or Intel Mac:

  1. Install Rust toolchain: https://rustup.rs
  2. From the w2w repository root, build release binaries:
       cargo build --release -p w2w-desktop -p w2w-netcheck
  3. Assemble w2w.app, .tar.gz, and .dmg:
       bash packaging/macos/package-macos.sh --version $Version

Or push a git tag (e.g. git tag $Version && git push origin $Version) to let
GitHub Actions (.github/workflows/release.yml) build automatically on
macos-14 (arm64) and macos-13 (x86_64).
"@
        Write-Utf8NoBomLF -Path (Join-Path $tplRoot "BUILD_MACOS.txt") -Content $buildGuide

        Assert-PrivacyClean -DirectoryPath $macTplStage -Label "macos-source-bundle"

        $macTplName = "w2w-$Version-macos-source-bundle.tar.gz"
        $macTplPath = Join-Path $ReleaseOutDir $macTplName
        Create-TarGz -SourceDir $macTplStage -ArchivePath $macTplPath

        $ProducedArtifacts.Add(@{
            Platform = "macOS (Bundle Template)"
            FileName = $macTplName
            Path     = $macTplPath
            Note     = "w2w.app skeleton, Info.plist, and DMG build scripts (native binary built on macOS / CI)"
        })
        $MissingPlatforms.Add("macOS compiled binary (run GitHub Actions macos-14/macos-13 or 'bash packaging/macos/package-macos.sh' on macOS)")
        Write-Host "  [OK] Created $macTplName (template bundle; native binary built on macOS / CI)" -ForegroundColor Green
    }

    # 5. Android -> w2w-<Version>-android-universal.apk
    Write-Host "[5/7] Packaging Android APK..." -ForegroundColor Yellow
    $apkCandidates = @()
    if (-not [string]::IsNullOrWhiteSpace($AndroidApk)) { $apkCandidates += $AndroidApk }
    $apkCandidates += @(
        (Join-Path $RepoRoot "android\app\build\outputs\apk\release\app-release.apk"),
        (Join-Path $RepoRoot "android\app\build\outputs\apk\release\app-release-unsigned.apk"),
        (Join-Path $RepoRoot "android\app\build\outputs\apk\debug\app-debug.apk"),
        (Join-Path $RepoRoot "dist\staging\android\w2w-$Version-android-universal.apk"),
        (Join-Path $RepoRoot "dist\staging\android\app-release.apk")
    )
    $foundApk = Find-FirstExistingFile $apkCandidates

    if ($foundApk) {
        $apkName = "w2w-$Version-android-universal.apk"
        $apkDest = Join-Path $ReleaseOutDir $apkName
        Copy-Item -Path $foundApk -Destination $apkDest -Force

        $apkNote = if ($foundApk -like "*debug*") {
            "Android universal APK (arm64-v8a / armeabi-v7a, debug-signed build)"
        } elseif ($foundApk -like "*unsigned*") {
            "Android universal APK (unsigned release build; sign with apksigner before distribution)"
        } else {
            "Android universal release APK (includes arm64-v8a & armeabi-v7a libw2w_core.so)"
        }

        $ProducedArtifacts.Add(@{
            Platform = "Android (universal)"
            FileName = $apkName
            Path     = $apkDest
            Note     = $apkNote
        })
        Write-Host "  [OK] Collected $apkName (from $([System.IO.Path]::GetFileName($foundApk)))" -ForegroundColor Green
    } else {
        $MissingPlatforms.Add("Android universal APK (build via cargo-ndk + ./gradlew assembleRelease)")
        Write-Host "  [SKIP] Android APK not found under android/app/build/outputs/apk/." -ForegroundColor DarkYellow
    }

    # 6. iOS / iPadOS -> prebuilt .ipa or standardized XcodeGen + SwiftPM source kit
    Write-Host "[6/7] Packaging iOS / iPadOS bundle..." -ForegroundColor Yellow
    $iosStagingDir = Join-Path $RepoRoot "dist\staging\ios"
    $iosPrebuilt = @()
    if (Test-Path $iosStagingDir) {
        $iosPrebuilt = @(Get-ChildItem -Path $iosStagingDir -File | Where-Object {
            $_.Name -like "*.ipa"
        })
    }
    $iosSourceDir = Join-Path $RepoRoot "ios"

    if ($iosPrebuilt.Count -gt 0) {
        Assert-PrivacyClean -DirectoryPath $iosStagingDir -Label "ios-prebuilt"
        foreach ($f in $iosPrebuilt) {
            $dest = Join-Path $ReleaseOutDir $f.Name
            Copy-Item -Path $f.FullName -Destination $dest -Force
            $ProducedArtifacts.Add(@{
                Platform = "iOS / iPadOS"
                FileName = $f.Name
                Path     = $dest
                Note     = "Prebuilt iOS / iPadOS .ipa release package"
            })
            Write-Host "  [OK] Collected $($f.Name)" -ForegroundColor Green
        }
    } elseif (Test-Path $iosSourceDir) {
        $iosStage = Join-Path $TempRoot "ios-source-bundle"
        $iosRootFolder = Join-Path $iosStage ("w2w-" + $Version + "-ios-source-bundle")
        $iosDestDir = Join-Path $iosRootFolder "ios"
        New-Item -ItemType Directory -Path $iosDestDir -Force | Out-Null

        $iosExcludeDirs = @(".build", ".swiftpm", "DerivedData", "build", "w2w.xcodeproj")
        Get-ChildItem -Path $iosSourceDir -Force | Where-Object {
            $iosExcludeDirs -notcontains $_.Name
        } | ForEach-Object {
            Copy-Item -Path $_.FullName -Destination (Join-Path $iosDestDir $_.Name) -Recurse -Force
        }
        Copy-CommonDocs -DestDir $iosRootFolder

        $iosGuide = @"
w2w iOS / iPadOS Source Bundle & XcodeGen Kit ($Version)
========================================================

This archive contains the complete native SwiftUI + VideoToolbox + ReplayKit iOS/iPadOS
project and zero-dependency SwiftPM protocol core (W2wCoreKit) for 5-platform w2w
interoperability (Windows, macOS, Linux, Android, iOS).

To build and install on iPhone / iPad using Xcode 16+ on macOS:

  1. Install XcodeGen:
       brew install xcodegen
  2. Run SwiftPM unit tests (wire/crypto/FEC/ADPCM/viewport parity):
       cd ios/W2wCoreKit && swift test
  3. Generate the Xcode project:
       cd ios && xcodegen generate
  4. Open ios/w2w.xcodeproj in Xcode, set your Development Team & App Group
     (group.com.w2w.app) on both W2wApp and W2wBroadcastExtension, then Run.

Note on iOS Host Mode: ReplayKit screen + audio broadcast is supported; non-jailbroken
iOS prohibits system-wide third-party touch injection, so iOS Host operates in honest
view-only mode (full controller mode works against Windows/macOS/Linux/Android hosts).
"@
        Write-Utf8NoBomLF -Path (Join-Path $iosRootFolder "BUILD_IOS.txt") -Content $iosGuide

        Assert-PrivacyClean -DirectoryPath $iosStage -Label "ios-source-bundle"

        $iosTarName = "w2w-$Version-ios-source-bundle.tar.gz"
        $iosTarPath = Join-Path $ReleaseOutDir $iosTarName
        Create-TarGz -SourceDir $iosStage -ArchivePath $iosTarPath

        $ProducedArtifacts.Add(@{
            Platform = "iOS / iPadOS (Beta · Source Kit, Paused)"
            FileName = $iosTarName
            Path     = $iosTarPath
            Note     = "Experimental Beta (paused, unverified on physical iOS hardware): XcodeGen project.yml, W2wApp, ReplayKit extension, and W2wCoreKit"
        })
        $MissingPlatforms.Add("iOS signed .ipa (Experimental Beta paused — no physical iOS device QA)")
        Write-Host "  [OK] Created $iosTarName (Experimental Beta source kit; iOS development paused)" -ForegroundColor Green
    } else {
        $MissingPlatforms.Add("iOS / iPadOS (ios/ directory not found)")
        Write-Host "  [SKIP] iOS directory not found." -ForegroundColor DarkYellow
    }

    # Final output directory privacy check
    Assert-PrivacyClean -DirectoryPath $ReleaseOutDir -Label "dist/$Version"

    # 7. Generate SHA256SUMS.txt and RELEASE_NOTES.md
    Write-Host "[7/7] Generating SHA256SUMS.txt and RELEASE_NOTES.md..." -ForegroundColor Yellow

    $artifactFiles = @(Get-ChildItem -Path $ReleaseOutDir -File | Where-Object {
        $_.Name -like "*.zip" -or $_.Name -like "*.tar.gz" -or $_.Name -like "*.dmg" -or $_.Name -like "*.apk" -or $_.Name -like "*.ipa"
    } | Sort-Object Name)

    $shaLines = New-Object System.Collections.Generic.List[string]
    $hashMap = @{}
    foreach ($f in $artifactFiles) {
        $hash = (Get-FileHash -Path $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $hashMap[$f.Name] = $hash
        $shaLines.Add("$hash  $($f.Name)")
    }

    $shaPath = Join-Path $ReleaseOutDir "SHA256SUMS.txt"
    Write-Utf8NoBomLF -Path $shaPath -Content (($shaLines -join "`n") + $(if ($shaLines.Count -gt 0) { "`n" } else { "" }))

    $tableRows = New-Object System.Collections.Generic.List[string]
    foreach ($item in $ProducedArtifacts) {
        $fInfo = Get-Item -Path $item.Path
        $sizeStr = Format-FileSize -Bytes $fInfo.Length
        $shortHash = if ($hashMap.ContainsKey($item.FileName)) { $hashMap[$item.FileName].Substring(0, 16) + "..." } else { "-" }
        $tableRows.Add("| $($item.Platform) | ``$($item.FileName)`` | $sizeStr | ``$shortHash`` | $($item.Note) |")
    }

    $missingSection = ""
    if ($MissingPlatforms.Count -gt 0) {
        $missingBullets = ($MissingPlatforms | ForEach-Object { "- $_" }) -join "`n"
        $missingSection = @"

### Pending / CI-Built Targets

$missingBullets
"@
    }

    $releaseDateUtc = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd")
    $releaseNotes = @"
# w2w $Version Release Notes

> Release Date (UTC): $releaseDateUtc
> License: AGPL-3.0-only (GNU Affero General Public License v3.0)
> Overview: Open-source, free, zero-login, zero-official-relay P2P remote desktop across Windows, macOS, Linux, and Android (4x4 host & controller core support; iOS experimental Beta paused).

---

## Release Artifacts

| Platform | File | Size | SHA-256 (prefix) | Contents |
|---|---|---|---|---|
$($tableRows -join "`n")

Full checksums are listed in ``SHA256SUMS.txt``.
$missingSection

---

## Verify Integrity (SHA-256)

- **Windows (PowerShell)**:
  ``````powershell
  Get-FileHash w2w-$Version-windows-x86_64.zip -Algorithm SHA256
  ``````
- **Linux**:
  ``````bash
  sha256sum -c SHA256SUMS.txt --ignore-missing
  ``````
- **macOS**:
  ``````bash
  shasum -a 256 -c SHA256SUMS.txt
  ``````

---

## Connectivity Expectations

- **Same LAN**: ~100% (automatic UDP 47820 discovery, direct connection without copy-paste)
- **Existing Overlay (Tailscale / ZeroTier / EasyTier / WireGuard)**: ~95%+ (auto-detected and prioritized)
- **Home Broadband / WiFi Direct**: Best-effort P2P with structured diagnostic triplets (verify with ``w2w-netcheck``)
- **Cellular 4G/5G Android Host**: Not guaranteed over raw P2P; switch to WiFi or an existing Overlay
- **Strict Enterprise / Campus / Hotel Firewalls**: Not guaranteed when UDP is blocked

---

## Security Architecture

- **End-to-End Encrypted**: All media and input traffic runs over WebRTC DTLS-SRTP directly between peers with no relay servers.
- **On-Demand Listening**: Host endpoints do not listen by default; ephemeral UDP sockets are bound only while hosting and closed immediately on disconnect.
- **Explicit Session Confirmation & SAS Verification**: Incoming connections require manual approval and 4-digit SAS fingerprint verification on the host.
- **Persistent Active Session Indicator**: Desktop hosts display an always-visible sharing status bar with one-click disconnect; Android hosts run a standard ``mediaProjection`` foreground service notification.
"@

    $notesPath = Join-Path $ReleaseOutDir "RELEASE_NOTES.md"
    Write-Utf8NoBomLF -Path $notesPath -Content $releaseNotes

    Write-Host ""
    Write-Host "==================================================================" -ForegroundColor Cyan
    Write-Host " Packaging completed! Output directory: dist/$Version" -ForegroundColor Green
    Write-Host "   - Artifacts : $($ProducedArtifacts.Count)" -ForegroundColor White
    Write-Host "   - Checksums : SHA256SUMS.txt" -ForegroundColor White
    Write-Host "   - Notes     : RELEASE_NOTES.md" -ForegroundColor White
    Write-Host "==================================================================" -ForegroundColor Cyan

    if ($Strict -and $MissingPlatforms.Count -gt 0) {
        Write-Error ("Strict mode enabled, missing platform binaries:`n - " + ($MissingPlatforms -join "`n - "))
        exit 1
    }
}
finally {
    if (Test-Path $TempRoot) {
        Remove-Item -Path $TempRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
