[CmdletBinding(DefaultParameterSetName = "Archive")]
param(
    [Parameter(Mandatory = $true, ParameterSetName = "Archive")]
    [string]$ArchivePath,
    [Parameter(Mandatory = $true, ParameterSetName = "Archive")]
    [ValidatePattern('^\d+\.\d+\.\d+$')]
    [string]$Version,
    [Parameter(Mandatory = $true, ParameterSetName = "Executable")]
    [string]$ExecutablePath,
    [Parameter(Mandatory = $true)]
    [ValidateSet("Auto", "Signed", "Unsigned")]
    [string]$SignatureMode,
    [string]$ExpectedSignerThumbprint = "",
    [switch]$RequireTimestamp
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$angleHashes = [ordered]@{
    "libEGL.dll" = "cc89ac986688c3bcdec9799fc589d415950c5e0c4d1fc88124e672108c98ea70"
    "libGLESv2.dll" = "2399d8f1d1d3ce7c729a8ceb6bda5a1df6f7c5b722cde8f4e482667b5799cb1d"
}

function Get-NormalizedThumbprint {
    param([AllowEmptyString()][string]$Thumbprint)

    return ($Thumbprint -replace '\s', '').ToUpperInvariant()
}

function Assert-ExecutableSignature {
    param([Parameter(Mandatory = $true)][string]$Path)

    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($SignatureMode -eq "Unsigned") {
        if ($signature.Status -ne [System.Management.Automation.SignatureStatus]::NotSigned) {
            throw "unsigned Portable executable Authenticode status is $($signature.Status), expected NotSigned: $Path"
        }
        return $signature
    }

    if ($SignatureMode -eq "Auto" -and
        $signature.Status -eq [System.Management.Automation.SignatureStatus]::NotSigned) {
        return $signature
    }

    if ($signature.Status -ne [System.Management.Automation.SignatureStatus]::Valid) {
        throw "signed Portable executable Authenticode status is $($signature.Status), expected Valid: $Path"
    }
    if ($null -eq $signature.SignerCertificate) {
        throw "signed Portable executable has no signer certificate: $Path"
    }
    if ($signature.SignerCertificate.Subject -eq $signature.SignerCertificate.Issuer) {
        throw "self-signed certificates are not accepted for a public Portable release: $Path"
    }
    $actualThumbprint = Get-NormalizedThumbprint $signature.SignerCertificate.Thumbprint
    if ([string]::IsNullOrWhiteSpace($actualThumbprint)) {
        throw "signed Portable executable has no signer thumbprint: $Path"
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedSignerThumbprint)) {
        $expectedThumbprint = Get-NormalizedThumbprint $ExpectedSignerThumbprint
        if ($actualThumbprint -ne $expectedThumbprint) {
            throw "Portable signer $actualThumbprint does not match expected release signer $expectedThumbprint"
        }
    }
    if ($RequireTimestamp -and $null -eq $signature.TimeStamperCertificate) {
        throw "signed Portable executable has no trusted timestamp: $Path"
    }
    return $signature
}

function Get-EntrySha256 {
    param([Parameter(Mandatory = $true)]$Entry)

    $stream = $Entry.Open()
    $sha256 = [Security.Cryptography.SHA256]::Create()
    try {
        $hash = $sha256.ComputeHash($stream)
        return ([BitConverter]::ToString($hash)).Replace("-", "").ToLowerInvariant()
    }
    finally {
        $sha256.Dispose()
        $stream.Dispose()
    }
}

function Write-SignatureSummary {
    param([Parameter(Mandatory = $true)]$Signature)

    Write-Output "PORTABLE_AUTHENTICODE=$($Signature.Status)"
    $manifestState = if ($Signature.Status -eq [System.Management.Automation.SignatureStatus]::Valid) {
        "signed"
    }
    else {
        "unsigned"
    }
    Write-Output "PORTABLE_SIGNATURE=$manifestState"
    if ($null -ne $Signature.SignerCertificate) {
        Write-Output "PORTABLE_SIGNER=$($Signature.SignerCertificate.Subject)"
        Write-Output "PORTABLE_SIGNER_THUMBPRINT=$($Signature.SignerCertificate.Thumbprint)"
    }
    if ($null -ne $Signature.TimeStamperCertificate) {
        Write-Output "PORTABLE_TIMESTAMPER=$($Signature.TimeStamperCertificate.Subject)"
    }
}

if ($SignatureMode -eq "Unsigned" -and
    (-not [string]::IsNullOrWhiteSpace($ExpectedSignerThumbprint) -or $RequireTimestamp)) {
    throw "unsigned verification cannot require a signer or timestamp"
}

if ($PSCmdlet.ParameterSetName -eq "Executable") {
    $resolvedExecutable = (Resolve-Path -LiteralPath $ExecutablePath -ErrorAction Stop).Path
    if (-not (Test-Path -LiteralPath $resolvedExecutable -PathType Leaf)) {
        throw "Portable executable is not a file: $resolvedExecutable"
    }
    $signature = Assert-ExecutableSignature -Path $resolvedExecutable
    Write-SignatureSummary -Signature $signature
    return
}

Add-Type -AssemblyName System.IO.Compression.FileSystem
$resolvedArchive = (Resolve-Path -LiteralPath $ArchivePath -ErrorAction Stop).Path
if (-not (Test-Path -LiteralPath $resolvedArchive -PathType Leaf)) {
    throw "Portable archive is not a file: $resolvedArchive"
}
$bundleName = "MuxDock-$Version-windows-x86_64-portable"
$expectedArchiveName = "$bundleName.zip"
if ([IO.Path]::GetFileName($resolvedArchive) -cne $expectedArchiveName) {
    throw "Portable archive must be named $expectedArchiveName"
}
$expectedEntries = @(
    "$bundleName/muxdock.exe",
    "$bundleName/libEGL.dll",
    "$bundleName/libGLESv2.dll",
    "$bundleName/README.txt",
    "$bundleName/licenses/ANGLE.txt",
    "$bundleName/licenses/JetBrainsMono.txt",
    "$bundleName/licenses/MuxDock.txt",
    "$bundleName/licenses/SymbolsNerdFont.txt",
    "$bundleName/licenses/ThirdPartyNotices.txt"
) | Sort-Object

$temporaryRoot = Join-Path `
    ([IO.Path]::GetTempPath()) `
    ("muxdock-portable-verify-" + [Guid]::NewGuid().ToString("N"))
$archive = $null
try {
    $archive = [IO.Compression.ZipFile]::OpenRead($resolvedArchive)
    $fileEntries = @(
        $archive.Entries |
            Where-Object { $_.Name.Length -gt 0 }
    )
    $actualEntries = @(
        $fileEntries |
            ForEach-Object { $_.FullName.Replace('\', '/') } |
            Sort-Object
    )
    $difference = @(Compare-Object $expectedEntries $actualEntries)
    if ($difference.Count -ne 0) {
        throw "Portable archive entries do not match the release payload contract"
    }
    foreach ($entry in $fileEntries) {
        if ($entry.Length -le 0) {
            throw "Portable archive contains an empty file: $($entry.FullName)"
        }
    }

    foreach ($name in $angleHashes.Keys) {
        $entryName = "$bundleName/$name"
        $entry = @(
            $fileEntries | Where-Object { $_.FullName.Replace('\', '/') -ceq $entryName }
        )
        if ($entry.Count -ne 1) {
            throw "Portable archive requires exactly one $entryName entry"
        }
        $actualHash = Get-EntrySha256 -Entry $entry[0]
        if ($actualHash -ne $angleHashes[$name]) {
            throw "Portable archive $name SHA-256 mismatch: expected $($angleHashes[$name]), found $actualHash"
        }
    }

    $executableEntryName = "$bundleName/muxdock.exe"
    $executableEntry = @(
        $fileEntries |
            Where-Object { $_.FullName.Replace('\', '/') -ceq $executableEntryName }
    )
    if ($executableEntry.Count -ne 1) {
        throw "Portable archive requires exactly one $executableEntryName entry"
    }
    [IO.Directory]::CreateDirectory($temporaryRoot) | Out-Null
    $temporaryExecutable = Join-Path $temporaryRoot "muxdock.exe"
    $input = $executableEntry[0].Open()
    $output = [IO.File]::Create($temporaryExecutable)
    try {
        $input.CopyTo($output)
    }
    finally {
        $output.Dispose()
        $input.Dispose()
    }
    $signature = Assert-ExecutableSignature -Path $temporaryExecutable
    Write-SignatureSummary -Signature $signature
    Write-Output "PORTABLE_ARCHIVE=$resolvedArchive"
}
finally {
    if ($null -ne $archive) {
        $archive.Dispose()
    }
    if (Test-Path -LiteralPath $temporaryRoot -PathType Container) {
        Remove-Item -LiteralPath $temporaryRoot -Recurse -Force
    }
}
