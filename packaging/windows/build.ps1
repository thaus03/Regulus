param(
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $OutputDirectory,
    [switch] $PortableZip
)

$ErrorActionPreference = 'Stop'
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Expected a numeric MSI version, got '$Version'"
}

$output = (New-Item -ItemType Directory -Path $OutputDirectory -Force).FullName
Push-Location (Join-Path $PSScriptRoot '../..')
try {
    $metadata = cargo metadata --locked --no-deps --format-version=1
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    $project = $metadata | ConvertFrom-Json
    $target = $project.target_directory
    $package = $project.packages | Where-Object name -eq 'regulus-ui'
    if ($package.version -ne $Version) { throw "Package version is not '$Version'" }
    cargo build --locked --release --no-default-features -p regulus-ui --bin regulus --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

    $binary = Join-Path $target 'x86_64-pc-windows-msvc/release/regulus.exe'
    $license = Join-Path $PWD 'LICENSE'
    $icon = Join-Path $PWD 'crates/regulus-ui/assets/icons/regulus.ico'
    $msi = Join-Path $output "Regulus-$Version-x86_64.msi"
    wix build -arch x64 -d "Version=$Version" -d "RegulusExe=$binary" -d "LicensePath=$license" -d "IconPath=$icon" `
        -out $msi (Join-Path $PSScriptRoot 'regulus.wxs')
    if ($LASTEXITCODE -ne 0) { throw 'WiX build failed' }

    if ($PortableZip) {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = Join-Path $output "Regulus-$Version-x86_64-portable.zip"
        if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip }
        $archive = [System.IO.Compression.ZipFile]::Open($zip, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $binary, 'regulus.exe')
            [void]($archive.CreateEntry('portable'))
            [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $license, 'LICENSE')
        } finally {
            $archive.Dispose()
        }
    }
} finally {
    Pop-Location
}
