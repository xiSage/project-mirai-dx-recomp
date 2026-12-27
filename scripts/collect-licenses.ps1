# Collects the license texts of the host and the 3dsrecomp build tool.
#
#   pwsh scripts/collect-licenses.ps1 -Destination <empty-directory>
#
# The destination receives only license texts and manifest.json. The manifest maps
# every package in the two dependency graphs to its license files. It never records
# local machine paths.
#
# Package-level license files are read from the crate sources. Some published crates
# omit their license files, and some packages carry third-party notices only inside
# data files; scripts/license-materials/<name>-<version>/ supplies those texts (see
# scripts/license-materials/README.md). Packages that still have no license text are
# listed in the manifest gaps and make the script exit with code 1.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Destination
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$materialsRoot = Join-Path $PSScriptRoot 'license-materials'
$projectUrl = 'https://github.com/xiSage/project-mirai-dx-recomp'
$zakuroUrl = 'https://github.com/fearkov/zakuro'
$recompUrl = 'https://github.com/fearkov/3dsrecomp'

function Invoke-CargoLines {
    param(
        [Parameter(Mandatory = $true)][string[]]$Arguments,
        [Parameter(Mandatory = $true)][string]$What
    )

    $lines = @(& cargo @Arguments)
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed (cargo $($Arguments -join ' ') exited $LASTEXITCODE)."
    }
    return $lines
}

function ConvertTo-SafeName {
    param([Parameter(Mandatory = $true)][string]$Value)

    return ($Value -replace '[^A-Za-z0-9._+-]', '_')
}

function Get-RepositoryUrl {
    param([Parameter(Mandatory = $true)]$Package)

    $repository = [string]$Package.repository
    if ($repository -match '^https?://') {
        return $repository.Trim()
    }
    return ''
}

function Get-PackageLicenseFiles {
    param([Parameter(Mandatory = $true)][string]$PackageDirectory)

    # Skip source, documentation and binary files even when their names mention a license.
    $nonTextExtensions = @(
        '.rs', '.c', '.h', '.cc', '.cpp', '.cxx', '.hpp', '.hh', '.m', '.mm',
        '.sh', '.bash', '.zsh', '.ps1', '.bat', '.cmd', '.py', '.js', '.mjs', '.cjs',
        '.jsx', '.ts', '.tsx', '.toml', '.json', '.jsonc', '.yaml', '.yml', '.xml',
        '.lock', '.cfg', '.ini', '.conf', '.mk', '.cmake', '.java', '.kt', '.go',
        '.rb', '.pl', '.php', '.swift', '.zig', '.wasm', '.ttf', '.otf', '.woff',
        '.woff2', '.png', '.jpg', '.jpeg', '.gif', '.bmp', '.ico', '.svg', '.pdf',
        '.zip', '.gz', '.tar', '.exe', '.dll', '.so', '.dylib', '.a', '.lib', '.o',
        '.obj', '.pdb', '.bin', '.dat', '.spv', '.glsl', '.wgsl', '.frag', '.vert',
        '.comp', '.s', '.asm'
    )
    $namePattern = '(?i)(licen[cs]e|copying|notice|unlicense|copyright|^ofl|^ufl|^patent)'
    # Font crates keep the font license in a .txt file under fonts/ without "license" in
    # its name. Match on the license wording so only actual license texts are collected.
    $fontLicenseMarker = '(?i)(Permission is hereby granted, free of charge|SIL OPEN FONT LICENSE Version|UBUNTU FONT LICEN[CS]E Version|Redistribution and use in source and binary forms|Licensed under the Apache License, Version 2.0|The origin of this software must not be misrepresented)'
    $candidates = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)

    foreach ($file in @(Get-ChildItem -LiteralPath $PackageDirectory -Recurse -File -Force)) {
        $relative = [System.IO.Path]::GetRelativePath($PackageDirectory, $file.FullName) -replace '\\', '/'
        $extension = $file.Extension.ToLowerInvariant()
        if ($file.Name -match $namePattern -and $nonTextExtensions -notcontains $extension) {
            [void]$candidates.Add($relative)
        }
        elseif ($relative -match '(?i)(^|/)fonts?/' -and $extension -eq '.txt' -and $file.Length -le 131072) {
            $text = [System.IO.File]::ReadAllText($file.FullName)
            if ($text -match $fontLicenseMarker) {
                [void]$candidates.Add($relative)
            }
        }
    }

    $list = [System.Collections.Generic.List[string]]::new()
    $list.AddRange($candidates)
    $list.Sort([System.StringComparer]::Ordinal)
    return $list.ToArray()
}

function Get-MaterialLicenseFiles {
    param([Parameter(Mandatory = $true)][string]$MaterialDirectory)

    $list = [System.Collections.Generic.List[string]]::new()
    foreach ($file in @(Get-ChildItem -LiteralPath $MaterialDirectory -Recurse -File -Force)) {
        $relative = [System.IO.Path]::GetRelativePath($MaterialDirectory, $file.FullName) -replace '\\', '/'
        $list.Add($relative)
    }
    $list.Sort([System.StringComparer]::Ordinal)
    return $list.ToArray()
}

function Copy-LicenseFile {
    param(
        [Parameter(Mandatory = $true)][string]$SourcePath,
        [Parameter(Mandatory = $true)][string]$RelativePath,
        [Parameter(Mandatory = $true)][string]$DestinationRoot,
        [AllowEmptyCollection()]
        [Parameter(Mandatory = $true)][System.Collections.Generic.HashSet[string]]$CopiedPaths
    )

    $directorySeparators = [char[]]@(
        [System.IO.Path]::DirectorySeparatorChar,
        [System.IO.Path]::AltDirectorySeparatorChar
    )
    $destinationPrefix = $DestinationRoot.TrimEnd($directorySeparators) + [System.IO.Path]::DirectorySeparatorChar
    $nativeRelative = $RelativePath -replace '/', [System.IO.Path]::DirectorySeparatorChar
    $targetPath = [System.IO.Path]::Combine($DestinationRoot, $nativeRelative)
    if (-not $targetPath.StartsWith($destinationPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to write outside the destination: $RelativePath"
    }
    if (-not $CopiedPaths.Add($RelativePath)) {
        throw "Duplicate license destination: $RelativePath"
    }
    if (-not (Test-Path -LiteralPath $SourcePath -PathType Leaf)) {
        throw "Missing license source for $RelativePath."
    }

    $targetDirectory = Split-Path -Parent $targetPath
    [void](New-Item -ItemType Directory -Force -Path $targetDirectory)
    Copy-Item -LiteralPath $SourcePath -Destination $targetPath -Force
    if (-not (Test-Path -LiteralPath $targetPath -PathType Leaf)) {
        throw "License copy did not create $RelativePath."
    }
    $sourceHash = (Get-FileHash -LiteralPath $SourcePath -Algorithm SHA256).Hash
    $targetHash = (Get-FileHash -LiteralPath $targetPath -Algorithm SHA256).Hash
    if ($sourceHash -ne $targetHash) {
        throw "License copy verification failed for $RelativePath."
    }
    return $RelativePath
}

$destPath = [System.IO.Path]::GetFullPath($Destination)
if ([System.IO.File]::Exists($destPath)) {
    throw 'Destination must be a directory, not a file.'
}
if ([System.IO.Directory]::Exists($destPath)) {
    $existingEntries = @(Get-ChildItem -LiteralPath $destPath -Force)
    if ($existingEntries.Count -gt 0) {
        throw 'Destination must be empty.'
    }
}
else {
    [void](New-Item -ItemType Directory -Force -Path $destPath)
}
if (-not (Test-Path -LiteralPath $destPath -PathType Container)) {
    throw 'Destination directory was not created.'
}

$rustcInfo = @(& rustc -vV)
if ($LASTEXITCODE -ne 0) {
    throw "rustc -vV failed with exit code $LASTEXITCODE."
}
$hostLines = @($rustcInfo | Where-Object { $_ -like 'host: *' })
if ($hostLines.Count -ne 1) {
    throw 'Could not determine the host target triple from rustc -vV.'
}
$targetTriple = $hostLines[0].Substring(6).Trim()

$artifacts = @(
    @{
        Name = 'mirai-host'
        Package = 'mirai-host'
        Manifest = (Join-Path $root 'Cargo.toml')
        ProjectWorkspace = $true
    },
    @{
        Name = '3dsrecomp'
        Package = 'recomp3ds'
        Manifest = (Join-Path $root '.build\tools\3dsrecomp\Cargo.toml')
        ProjectWorkspace = $false
    }
)

$copiedPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
$allComponents = [System.Collections.Generic.List[object]]::new()
$allGaps = [System.Collections.Generic.List[object]]::new()
$artifactSummaries = [System.Collections.Generic.List[object]]::new()
$globalNotes = [System.Collections.Generic.List[string]]::new()
$recompNoteAdded = $false
$readFontsNoteAdded = $false
$sdlNoteAdded = $false

foreach ($artifact in $artifacts) {
    if (-not (Test-Path -LiteralPath $artifact.Manifest -PathType Leaf)) {
        if ($artifact.Name -eq '3dsrecomp') {
            throw 'Missing .build/tools/3dsrecomp/Cargo.toml; prepare the tool first with pwsh tools/3dsrecomp/pin.ps1.'
        }
        throw "Missing manifest for $($artifact.Name): $($artifact.Manifest)"
    }

    $metadataLines = @(Invoke-CargoLines -Arguments @(
        'metadata', '--format-version', '1', '--locked',
        '--filter-platform', $targetTriple,
        '--manifest-path', $artifact.Manifest
    ) -What "cargo metadata for $($artifact.Name)")
    $metadata = ($metadataLines -join "`n") | ConvertFrom-Json

    $packageMap = @{}
    foreach ($package in $metadata.packages) {
        $key = "$($package.name) $($package.version)"
        if ($packageMap.ContainsKey($key)) {
            throw "cargo metadata lists duplicate package $key for $($artifact.Name)."
        }
        $packageMap[$key] = $package
    }
    $workspaceMemberIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($memberId in $metadata.workspace_members) {
        [void]$workspaceMemberIds.Add([string]$memberId)
    }

    $artifactPackage = @($metadata.packages | Where-Object { $_.name -eq $artifact.Package })
    if ($artifactPackage.Count -ne 1) {
        throw "Expected one package named $($artifact.Package) for $($artifact.Name), found $($artifactPackage.Count)."
    }

    $treeLines = @(Invoke-CargoLines -Arguments @(
        'tree', '--locked',
        '--manifest-path', $artifact.Manifest,
        '--package', $artifact.Package,
        '--edges', 'normal,build',
        '--prefix', 'none', '--format', '{p}',
        '--target', $targetTriple
    ) -What "cargo tree for $($artifact.Name)")
    $selectedKeys = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($line in $treeLines) {
        $trimmed = $line.Trim()
        if ($trimmed -eq '') {
            continue
        }
        if ($trimmed -notmatch '^(?<name>\S+) v(?<version>\S+)') {
            throw "Unexpected cargo tree line for $($artifact.Name): $trimmed"
        }
        [void]$selectedKeys.Add("$($Matches['name']) $($Matches['version'])")
    }
    if ($selectedKeys.Count -eq 0) {
        throw "cargo tree returned no packages for $($artifact.Name)."
    }
    $sortedKeys = [System.Collections.Generic.List[string]]::new()
    $sortedKeys.AddRange($selectedKeys)
    $sortedKeys.Sort([System.StringComparer]::Ordinal)

    $artifactComponents = [System.Collections.Generic.List[object]]::new()
    $artifactFileCount = 0
    $artifactGapCount = 0
    $vendorRootDirectory = [System.IO.Path]::GetFullPath((Join-Path $root 'vendor'))
    $toolRootDirectory = [System.IO.Path]::GetFullPath((Join-Path $root '.build\tools\3dsrecomp'))

    foreach ($key in $sortedKeys) {
        if (-not $packageMap.ContainsKey($key)) {
            throw "cargo tree lists $key for $($artifact.Name), but cargo metadata does not contain that package."
        }
        $package = $packageMap[$key]
        $packageName = [string]$package.name
        $packageVersion = [string]$package.version
        $packageDirectory = Split-Path -Parent ([string]$package.manifest_path)
        if (-not (Test-Path -LiteralPath $packageDirectory -PathType Container)) {
            throw "Missing source directory for $key."
        }
        $packageDirectoryFull = [System.IO.Path]::GetFullPath($packageDirectory)

        $isRegistry = $false
        if ($package.source -and ([string]$package.source) -like 'registry+*') {
            $isRegistry = $true
        }
        $origin = ''
        $sourceUrl = ''
        $isProjectPackage = $false
        if ($isRegistry) {
            $origin = 'registry'
            $sourceUrl = Get-RepositoryUrl -Package $package
            if ($sourceUrl -eq '') {
                $sourceUrl = "https://crates.io/crates/$packageName/$packageVersion"
            }
        }
        elseif ($artifact.ProjectWorkspace -and $workspaceMemberIds.Contains([string]$package.id)) {
            $isProjectPackage = $true
            $origin = 'project'
            $sourceUrl = $projectUrl
        }
        elseif ($packageDirectoryFull.Equals($vendorRootDirectory, [System.StringComparison]::OrdinalIgnoreCase) -or
            $packageDirectoryFull.StartsWith($vendorRootDirectory + [System.IO.Path]::DirectorySeparatorChar, [System.StringComparison]::OrdinalIgnoreCase)) {
            $origin = 'vendored'
            if ($packageName -like 'zakuro-*') {
                $sourceUrl = $zakuroUrl
            }
            elseif ($packageName -in @('recomp-abi', 'recomp3ds')) {
                $sourceUrl = $recompUrl
            }
            else {
                $sourceUrl = Get-RepositoryUrl -Package $package
            }
        }
        elseif ($packageDirectoryFull.Equals($toolRootDirectory, [System.StringComparison]::OrdinalIgnoreCase) -or
            $packageDirectoryFull.StartsWith($toolRootDirectory + [System.IO.Path]::DirectorySeparatorChar, [System.StringComparison]::OrdinalIgnoreCase)) {
            $origin = 'tool-source'
            if ($packageName -in @('recomp-abi', 'recomp3ds')) {
                $sourceUrl = $recompUrl
            }
            else {
                $sourceUrl = Get-RepositoryUrl -Package $package
            }
        }
        else {
            $origin = 'path'
            $sourceUrl = Get-RepositoryUrl -Package $package
        }

        $licenseText = ''
        if ($package.license) {
            $licenseText = [string]$package.license
        }
        elseif ($isProjectPackage) {
            $licenseText = 'MIT'
        }

        $componentFiles = @(Get-PackageLicenseFiles -PackageDirectory $packageDirectory)
        if ($package.license_file) {
            $declaredRelative = ([string]$package.license_file) -replace '\\', '/'
            $declaredPath = Join-Path $packageDirectory $declaredRelative
            if (Test-Path -LiteralPath $declaredPath -PathType Leaf) {
                $componentFiles = @(@($componentFiles) + @($declaredRelative) | Sort-Object -Unique)
            }
        }

        $componentName = ConvertTo-SafeName -Value $packageName
        $componentVersion = ConvertTo-SafeName -Value $packageVersion
        $componentDirectory = "$($artifact.Name)/$componentName-$componentVersion"
        $componentNotes = [System.Collections.Generic.List[string]]::new()
        $componentFileResults = [System.Collections.Generic.List[string]]::new()
        $licenseTextOrigin = 'package'
        $hasRootLicense = @($componentFiles | Where-Object { $_ -notmatch '/' }).Count -gt 0

        $materialDirectory = Join-Path $materialsRoot ("{0}-{1}" -f $packageName, $packageVersion)
        $materialFiles = @()
        if (Test-Path -LiteralPath $materialDirectory -PathType Container) {
            $materialFiles = @(Get-MaterialLicenseFiles -MaterialDirectory $materialDirectory)
        }
        $useMaterial = $false
        $useProjectLicense = $false
        $useVendorLicense = $false
        if ($materialFiles.Count -gt 0) {
            $useMaterial = $true
        }
        elseif (-not $hasRootLicense) {
            if ($isProjectPackage) {
                $useProjectLicense = $true
            }
            elseif ($origin -eq 'vendored' -and $packageName -like 'zakuro-*') {
                $useVendorLicense = $true
            }
        }

        $sdlFiles = @()
        $ownPackageFiles = @($componentFiles)
        if ($packageName -eq 'sdl3-src') {
            $sdlFiles = @($componentFiles | Where-Object { $_ -like 'SDL/*' })
            $ownPackageFiles = @($componentFiles | Where-Object { $_ -notlike 'SDL/*' })
            if ($sdlFiles.Count -gt 0) {
                $componentNotes.Add('License files under SDL/ are recorded under the SDL3 component.')
            }
        }

        foreach ($relative in $ownPackageFiles) {
            $sourcePath = Join-Path $packageDirectory ($relative -replace '/', [System.IO.Path]::DirectorySeparatorChar)
            $destinationRelative = "$componentDirectory/$relative"
            [void](Copy-LicenseFile -SourcePath $sourcePath -RelativePath $destinationRelative -DestinationRoot $destPath -CopiedPaths $copiedPaths)
            $componentFileResults.Add($destinationRelative)
        }
        if ($useMaterial) {
            foreach ($relative in $materialFiles) {
                $sourcePath = Join-Path $materialDirectory ($relative -replace '/', [System.IO.Path]::DirectorySeparatorChar)
                $destinationRelative = "$componentDirectory/$relative"
                [void](Copy-LicenseFile -SourcePath $sourcePath -RelativePath $destinationRelative -DestinationRoot $destPath -CopiedPaths $copiedPaths)
                $componentFileResults.Add($destinationRelative)
            }
            if ($ownPackageFiles.Count -gt 0 -or $sdlFiles.Count -gt 0) {
                $licenseTextOrigin = 'package+repository-material'
            }
            else {
                $licenseTextOrigin = 'repository-material'
            }
            if ($packageName -in @('recomp-abi', 'recomp3ds')) {
                $componentNotes.Add('Upstream declares MIT in Cargo.toml but ships no LICENSE file or copyright line; the MIT terms come from repository license materials without a copyright line (see THIRD_PARTY_NOTICES.md).')
            }
            elseif (-not $hasRootLicense) {
                $componentNotes.Add('The published package does not include a standalone license file; the license texts were supplied by the repository license materials for this package version.')
            }
            elseif ($packageName -eq 'read-fonts') {
                $componentNotes.Add('The package licenses its own code under MIT or Apache-2.0; the Adobe Glyph List and ITC Zapf Dingbats data files carry an additional BSD-style notice, supplied as separate repository license material.')
            }
            else {
                $componentNotes.Add('Supplementary license texts for embedded third-party components were supplied by repository license materials.')
            }
        }
        elseif ($useProjectLicense) {
            $sourcePath = Join-Path $root 'LICENSE'
            $destinationRelative = "$componentDirectory/LICENSE"
            [void](Copy-LicenseFile -SourcePath $sourcePath -RelativePath $destinationRelative -DestinationRoot $destPath -CopiedPaths $copiedPaths)
            $componentFileResults.Add($destinationRelative)
            $licenseTextOrigin = 'project-license'
            if ([string]::IsNullOrEmpty([string]$package.license)) {
                $componentNotes.Add('The crate manifest declares no license; the repository LICENSE applies to project code.')
            }
        }
        elseif ($useVendorLicense) {
            $sourcePath = Join-Path $root 'vendor\zakuro\LICENSE.zakuro'
            $destinationRelative = "$componentDirectory/LICENSE.zakuro"
            [void](Copy-LicenseFile -SourcePath $sourcePath -RelativePath $destinationRelative -DestinationRoot $destPath -CopiedPaths $copiedPaths)
            $componentFileResults.Add($destinationRelative)
            $licenseTextOrigin = 'vendor-license'
            $componentNotes.Add('The crate has no license file of its own; the vendored workspace LICENSE.zakuro applies.')
        }

        if ($componentFileResults.Count -eq 0) {
            $licenseTextOrigin = 'missing'
            $gapReason = 'No standalone license file was found in the package and no repository license material is available.'
            $gap = [ordered]@{
                artifact = $artifact.Name
                name = $packageName
                version = $packageVersion
                license = $licenseText
                reason = $gapReason
            }
            $allGaps.Add($gap)
            $artifactGapCount += 1
        }
        else {
            $artifactFileCount += $componentFileResults.Count
        }

        if ($packageName -in @('recomp-abi', 'recomp3ds') -and $useMaterial -and -not $recompNoteAdded) {
            $globalNotes.Add('recomp-abi and recomp3ds declare MIT in their Cargo.toml files but upstream ships no LICENSE file or copyright line. The repository provides the MIT terms as license materials without adding a copyright line.')
            $recompNoteAdded = $true
        }
        if ($packageName -eq 'read-fonts' -and $useMaterial -and -not $readFontsNoteAdded) {
            $globalNotes.Add('read-fonts embeds the Adobe Glyph List and ITC Zapf Dingbats data under an Adobe BSD-style notice inside data/glyphlist.txt and data/zapfdingbats.txt; the notice is supplied as standalone repository license material.')
            $readFontsNoteAdded = $true
        }

        $component = [ordered]@{
            artifact = $artifact.Name
            name = $packageName
            version = $packageVersion
            license = $licenseText
            origin = $origin
        }
        if ($sourceUrl -ne '') {
            $component['source'] = $sourceUrl
        }
        $component['licenseFiles'] = @($componentFileResults)
        $component['licenseTextOrigin'] = $licenseTextOrigin
        if ($componentNotes.Count -gt 0) {
            $component['notes'] = @($componentNotes)
        }
        $artifactComponents.Add($component)

        if ($packageName -eq 'sdl3-src' -and $sdlFiles.Count -gt 0) {
            $sdlDirectory = "$($artifact.Name)/SDL3-$componentVersion"
            $sdlResults = [System.Collections.Generic.List[string]]::new()
            foreach ($relative in $sdlFiles) {
                $stripped = $relative.Substring(4)
                if ($stripped -eq '') {
                    throw 'Unexpected SDL/ directory entry.'
                }
                $sourcePath = Join-Path $packageDirectory ($relative -replace '/', [System.IO.Path]::DirectorySeparatorChar)
                $destinationRelative = "$sdlDirectory/$stripped"
                [void](Copy-LicenseFile -SourcePath $sourcePath -RelativePath $destinationRelative -DestinationRoot $destPath -CopiedPaths $copiedPaths)
                $sdlResults.Add($destinationRelative)
            }
            $artifactFileCount += $sdlResults.Count
            $sdlComponent = [ordered]@{
                artifact = $artifact.Name
                name = 'SDL3'
                version = $packageVersion
                license = 'Zlib'
                origin = 'sdl3-source'
                source = 'https://github.com/libsdl-org/SDL'
                licenseFiles = @($sdlResults)
                licenseTextOrigin = 'package-nested'
                notes = @("SDL3 $packageVersion is built from the SDL/ tree of the sdl3-src package; the files include the SDL3 license and licenses of bundled parts (hidapi, yuv2rgb).")
            }
            $artifactComponents.Add($sdlComponent)
            if (-not $sdlNoteAdded) {
                $globalNotes.Add('SDL3 is built from source through sdl3-src; its nested license files are recorded under a separate SDL3 component.')
                $sdlNoteAdded = $true
            }
        }
    }

    $sortedComponents = @($artifactComponents | Sort-Object -Property @{ Expression = { $_['name'] } }, @{ Expression = { $_['version'] } })
    foreach ($component in $sortedComponents) {
        $allComponents.Add($component)
    }
    $artifactSummaries.Add([ordered]@{
            name = $artifact.Name
            package = $artifact.Package
            version = [string]$artifactPackage[0].version
            components = $artifactComponents.Count
            licenseFiles = $artifactFileCount
            gaps = $artifactGapCount
        })
}

$manifest = [ordered]@{
    schemaVersion = 1
    generatedBy = 'scripts/collect-licenses.ps1'
    target = $targetTriple
    artifacts = @($artifactSummaries)
    components = @($allComponents)
    gaps = @($allGaps)
}
if ($globalNotes.Count -gt 0) {
    $manifest['notes'] = @($globalNotes)
}

$manifestPath = Join-Path $destPath 'manifest.json'
$manifestJson = (ConvertTo-Json -InputObject $manifest -Depth 8) + "`n"
[System.IO.File]::WriteAllText($manifestPath, $manifestJson, [System.Text.UTF8Encoding]::new($false))
if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
    throw 'manifest.json was not written.'
}

$forbiddenPaths = [System.Collections.Generic.List[string]]::new()
foreach ($candidate in @($root, $destPath, $PSScriptRoot, $env:CARGO_HOME, $env:USERPROFILE)) {
    if (-not [string]::IsNullOrEmpty($candidate)) {
        $fullCandidate = [System.IO.Path]::GetFullPath($candidate).TrimEnd([char[]]@('\', '/'))
        if ($fullCandidate -ne '' -and -not $forbiddenPaths.Contains($fullCandidate)) {
            $forbiddenPaths.Add($fullCandidate)
        }
    }
}

$outputFiles = @(Get-ChildItem -LiteralPath $destPath -Recurse -File -Force)
foreach ($outputFile in $outputFiles) {
    $relativeOutput = [System.IO.Path]::GetRelativePath($destPath, $outputFile.FullName) -replace '\\', '/'
    $outputText = [System.IO.File]::ReadAllText($outputFile.FullName)
    foreach ($forbidden in $forbiddenPaths) {
        if ($outputText.IndexOf($forbidden, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "Generated output contains a local path in $relativeOutput."
        }
    }
    if ($outputText -match '(?i)(^|[^A-Za-z0-9])[A-Za-z]:[/\\]') {
        throw "Generated output contains a drive-letter path in $relativeOutput."
    }
}

Write-Output ("collected {0} license file(s) for {1} component(s) across {2} artifact(s); gaps: {3}" -f $copiedPaths.Count, $allComponents.Count, $artifactSummaries.Count, $allGaps.Count)
foreach ($gap in $allGaps) {
    Write-Output ("gap: {0} {1} {2} ({3}): {4}" -f $gap['artifact'], $gap['name'], $gap['version'], $gap['license'], $gap['reason'])
}
foreach ($note in $globalNotes) {
    Write-Output ("note: {0}" -f $note)
}
if ($allGaps.Count -gt 0) {
    exit 1
}
