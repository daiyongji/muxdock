[CmdletBinding()]
param(
    [string]$OutputDirectory = "target\portable",
    [switch]$SkipBuild,
    [Alias("UnsignedPreview")]
    [switch]$Unsigned,
    [string]$Signer = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Invoke-Checked {
    param(
        [Parameter(Mandatory = $true)][string]$Command,
        [Parameter(Mandatory = $true)][string[]]$Arguments
    )

    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Command $($Arguments -join ' ') failed with exit $LASTEXITCODE"
    }
}

$repositoryRoot = $PSScriptRoot
$stagingRoot = $null
$archivePath = $null
$archiveReady = $false
Push-Location $repositoryRoot
try {
    $packagerSource = Get-Content -LiteralPath "Packager.toml" -Raw
    $versionMatch = [regex]::Match(
        $packagerSource,
        '(?m)^version\s*=\s*"([^"]+)"\s*$'
    )
    if (-not $versionMatch.Success) {
        throw "cannot read the release version from Packager.toml"
    }
    $version = $versionMatch.Groups[1].Value

    if ($Unsigned -and -not [string]::IsNullOrWhiteSpace($Signer)) {
        throw "-Signer cannot be used with -Unsigned"
    }

    if (-not $SkipBuild) {
        $installedUpdaterEnvironment = @(
            "MUXDOCK_UPDATE_ENDPOINT",
            "MUXDOCK_UPDATE_PUBKEY",
            "CARGO_PACKAGER_SIGN_PRIVATE_KEY",
            "CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD"
        )
        $savedEnvironment = @{}
        try {
            foreach ($name in $installedUpdaterEnvironment) {
                $savedEnvironment[$name] = [Environment]::GetEnvironmentVariable(
                    $name,
                    [EnvironmentVariableTarget]::Process
                )
                [Environment]::SetEnvironmentVariable(
                    $name,
                    $null,
                    [EnvironmentVariableTarget]::Process
                )
            }
            Invoke-Checked cargo @("xtask", "release-build", "--portable")
        }
        finally {
            foreach ($name in $installedUpdaterEnvironment) {
                [Environment]::SetEnvironmentVariable(
                    $name,
                    $savedEnvironment[$name],
                    [EnvironmentVariableTarget]::Process
                )
            }
        }
    }

    $binaryPath = Join-Path $repositoryRoot "target\release\muxdock.exe"
    if (-not (Test-Path -LiteralPath $binaryPath -PathType Leaf)) {
        throw "Portable executable is missing: $binaryPath"
    }
    if (-not [string]::IsNullOrWhiteSpace($Signer)) {
        $resolvedSigner = (Resolve-Path -LiteralPath $Signer -ErrorAction Stop).Path
        if (-not (Test-Path -LiteralPath $resolvedSigner -PathType Leaf)) {
            throw "Portable signer is not a file: $resolvedSigner"
        }
        & $resolvedSigner $binaryPath
        if (-not $?) {
            throw "Portable signer failed: $resolvedSigner"
        }
        if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {
            throw "Portable signer failed with exit $LASTEXITCODE`: $resolvedSigner"
        }
    }

    $signatureMode = if ($Unsigned) {
        "Unsigned"
    }
    elseif (-not [string]::IsNullOrWhiteSpace($Signer)) {
        "Signed"
    }
    else {
        "Auto"
    }
    $verifier = Join-Path $repositoryRoot "verify_portable_windows.ps1"
    $verifyExecutableParameters = @{
        ExecutablePath = $binaryPath
        SignatureMode = $signatureMode
        RequireTimestamp = (-not [string]::IsNullOrWhiteSpace($Signer))
    }
    & $verifier @verifyExecutableParameters

    $outputRoot = if ([IO.Path]::IsPathRooted($OutputDirectory)) {
        [IO.Path]::GetFullPath($OutputDirectory)
    } else {
        [IO.Path]::GetFullPath((Join-Path $repositoryRoot $OutputDirectory))
    }
    [IO.Directory]::CreateDirectory($outputRoot) | Out-Null

    $bundleName = "MuxDock-$version-windows-x86_64-portable"
    $archivePath = Join-Path $outputRoot "$bundleName.zip"
    if (Test-Path -LiteralPath $archivePath) {
        throw "portable archive already exists: $archivePath"
    }

    $stagingRoot = [IO.Path]::GetFullPath(
        (Join-Path $outputRoot ".staging-$version-$PID")
    )
    $expectedPrefix = $outputRoot.TrimEnd(
        [IO.Path]::DirectorySeparatorChar,
        [IO.Path]::AltDirectorySeparatorChar
    ) + [IO.Path]::DirectorySeparatorChar
    if (-not $stagingRoot.StartsWith(
        $expectedPrefix,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "portable staging path escaped the output directory"
    }
    if (Test-Path -LiteralPath $stagingRoot) {
        throw "portable staging directory already exists: $stagingRoot"
    }

    $bundleRoot = Join-Path $stagingRoot $bundleName
    [IO.Directory]::CreateDirectory($bundleRoot) | Out-Null
    $payload = @(
        @{ Source = $binaryPath; Destination = "muxdock.exe" },
        @{ Source = "target\release\libEGL.dll"; Destination = "libEGL.dll" },
        @{ Source = "target\release\libGLESv2.dll"; Destination = "libGLESv2.dll" },
        @{ Source = "packaging\windows\portable\README.txt"; Destination = "README.txt" },
        @{ Source = "packaging\windows\angle\LICENSE.txt"; Destination = "licenses\ANGLE.txt" },
        @{ Source = "assets\fonts\LICENSE-JetBrainsMono.txt"; Destination = "licenses\JetBrainsMono.txt" },
        @{ Source = "assets\fonts\LICENSE-SymbolsNerdFont.txt"; Destination = "licenses\SymbolsNerdFont.txt" },
        @{ Source = "LICENSE"; Destination = "licenses\MuxDock.txt" },
        @{ Source = "packaging\licenses\ThirdPartyNotices.txt"; Destination = "licenses\ThirdPartyNotices.txt" }
    )

    foreach ($item in $payload) {
        $source = if ([IO.Path]::IsPathRooted($item.Source)) {
            $item.Source
        }
        else {
            Join-Path $repositoryRoot $item.Source
        }
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
            throw "portable payload is missing: $source"
        }
        $destination = Join-Path $bundleRoot $item.Destination
        [IO.Directory]::CreateDirectory(
            [IO.Path]::GetDirectoryName($destination)
        ) | Out-Null
        Copy-Item -LiteralPath $source -Destination $destination
    }

    [IO.Compression.ZipFile]::CreateFromDirectory(
        $stagingRoot,
        $archivePath,
        [IO.Compression.CompressionLevel]::Optimal,
        $false
    )

    $verifyArchiveParameters = @{
        ArchivePath = $archivePath
        Version = $version
        SignatureMode = $signatureMode
        RequireTimestamp = (-not [string]::IsNullOrWhiteSpace($Signer))
    }
    & $verifier @verifyArchiveParameters
    $archiveReady = $true

    $archiveItem = Get-Item -LiteralPath $archivePath
    $archiveHash = Get-FileHash -Algorithm SHA256 -LiteralPath $archivePath
    Write-Output "PORTABLE_PATH=$($archiveItem.FullName)"
    Write-Output "PORTABLE_SIZE=$($archiveItem.Length)"
    Write-Output "PORTABLE_SHA256=$($archiveHash.Hash.ToLowerInvariant())"
} finally {
    if ($null -ne $stagingRoot -and (Test-Path -LiteralPath $stagingRoot)) {
        Remove-Item -LiteralPath $stagingRoot -Recurse -Force
    }
    if (-not $archiveReady -and
        $null -ne $archivePath -and
        (Test-Path -LiteralPath $archivePath -PathType Leaf)) {
        Remove-Item -LiteralPath $archivePath -Force
    }
    Pop-Location
}
