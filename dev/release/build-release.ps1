param(
    # A trial: the installer is built, unsigned, as a test installation (its
    # own AppId and directory, no shortcuts), from the working tree as it
    # is. It goes to target\release-out\test-<version> with
    # DO-NOT-PUBLISH.txt and is never to be given to anyone.
    [switch]$Test,
    # Use the programs in target\dist as they are instead of building them.
    [switch]$NoBuild
)
# Builds a release of ImapBro for Windows, in this order:
#   1. the checks that need no build: the version, a clean commit, the
#      third-party notices matching the dependencies, a real licence text
#   2. the dist build of both programs with --remap-path-prefix, then the
#      proof that they carry no path and no user name of this machine
#      (exe_paths.py) and the version and publisher in their properties
#   3. the signature of both programs (sign.ps1 checks each one it makes)
#   4. the installer (Inno Setup, packaging\windows\imapbro.iss); ISCC signs
#      the uninstaller and the installer through sign.ps1
#   5. every signature checked once more, SHA256SUMS.txt and build.txt
# Anything that fails leaves DO-NOT-PUBLISH.txt in the output directory and
# a non-zero exit code. Nothing is uploaded or published by this script.
#
# A release is built on the owner's machine, never in CI, and only when the
# owner asks for one.
#
# Run:    pwsh -File dev\release\build-release.ps1 [-Test]
# Result: target\release-out\<version>\
$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$iscc = Join-Path $PSScriptRoot "tools\inno\ISCC.exe"
$sign = Join-Path $PSScriptRoot "sign.ps1"
$paths = Join-Path $PSScriptRoot "exe_paths.py"
$iss = Join-Path $root "packaging\windows\imapbro.iss"
$notices = Join-Path $root "packaging\notices\THIRD-PARTY-NOTICES.txt"
$licence = Join-Path $root "packaging\windows\license.txt"
$Publisher = "Sve je dobro j.d.o.o."
$DoNot = "DO-NOT-PUBLISH.txt"
$programs = @("imapbro-app.exe", "imapbro.exe")

function Fail($dir, $message) {
    if ($dir -and (Test-Path $dir)) {
        Set-Content -LiteralPath (Join-Path $dir $DoNot) -Value "This release is not right: $message" -Encoding utf8
    }
    throw $message
}

# 1. The checks. The version has one place, [workspace.package] in Cargo.toml.
$cargo = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargo -notmatch '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { throw "No version in [workspace.package]." }
$version = $Matches[1]
if ($version -notmatch '^(\d+)\.(\d+)\.(\d+)$') { throw "The version is not X.Y.Z: $version" }
$numVersion = "$version.0"

Push-Location $root
try {
    $dirty = git status --porcelain --untracked-files=no
    if ($LASTEXITCODE -ne 0) { throw "git status failed." }
    if ($dirty -and -not $Test) { throw "There are changes that are not committed; a release is built from a commit only." }
    $commit = git rev-parse --short HEAD
    $epoch = git log -1 --format=%ct
    if ($LASTEXITCODE -ne 0 -or -not $epoch) { throw "git log failed." }
} finally { Pop-Location }
if ($NoBuild -and -not $Test) { throw "-NoBuild is for a trial only (-Test): a release is built from its commit." }

python -I (Join-Path $root "dev\notices.py") check
if ($LASTEXITCODE -ne 0) { throw "THIRD-PARTY-NOTICES.txt does not match the dependencies, or a licence is not an accepted one (dev/notices.py, exit code $LASTEXITCODE)." }

# The licence page: the text in packaging\windows\license.txt, once it is the
# real one. The placeholder stops a release; a trial is built without the page.
$licenceText = Get-Content -LiteralPath $licence -Raw -Encoding utf8
$placeholder = $licenceText -match 'PLACEHOLDER|DRAFT'
if ($placeholder -and -not $Test) { throw "packaging\windows\license.txt is still the placeholder: a release needs the real licence." }

# The product keys are activated for (crates\imapbro-core\src\license.rs).
# Built with none, the program could not activate a key of ImapBro Pro.
$licensing = Get-Content -LiteralPath (Join-Path $root "crates\imapbro-core\src\license.rs") -Raw -Encoding utf8
if ($licensing -notmatch 'const PRODUCT: &str = "pdt_[^"]+";' -and -not $Test) { throw "crates\imapbro-core\src\license.rs names no product at the shop (PRODUCT): a release could not activate a license key." }

$outDir = Join-Path $root ("target\release-out\" + $(if ($Test) { "test-$version" } else { $version }))
$stage = Join-Path $outDir "stage"
if (Test-Path -LiteralPath $outDir) {
    # A finished release of another commit is not written over.
    $old = Join-Path $outDir "build.txt"
    if (-not $Test -and (Test-Path $old) -and -not (Test-Path (Join-Path $outDir $DoNot)) -and
            -not (Select-String -LiteralPath $old -SimpleMatch "commit=$commit" -Quiet)) {
        throw "$outDir holds a finished release of another commit. Move it away first."
    }
    Remove-Item -LiteralPath $outDir -Recurse -Force
}
New-Item -ItemType Directory -Force $stage | Out-Null
Set-Content -LiteralPath (Join-Path $outDir $DoNot) -Encoding utf8 -Value "Being built, or the build was cut short."

try {
    # 2. The dist build. The options go into this process's environment only.
    if (-not $NoBuild) {
        $flags = python -I $paths flags
        if ($LASTEXITCODE -ne 0 -or "$flags" -notmatch '--remap-path-prefix=') { throw "exe_paths.py gave no build options." }
        $old = @{ epoch = $env:SOURCE_DATE_EPOCH; flags = $env:CARGO_ENCODED_RUSTFLAGS }
        $env:SOURCE_DATE_EPOCH = $epoch
        $env:CARGO_ENCODED_RUSTFLAGS = "$flags"
        Push-Location $root
        try {
            Write-Host "== dist build $version ($commit)"
            cargo build --profile dist -p imapbro-app -p imapbro-cli
            if ($LASTEXITCODE -ne 0) { throw "cargo build failed." }
        } finally {
            Pop-Location
            $env:SOURCE_DATE_EPOCH = $old.epoch
            $env:CARGO_ENCODED_RUSTFLAGS = $old.flags
        }
    }
    $staged = @()
    foreach ($name in $programs) {
        $built = Join-Path $root "target\dist\$name"
        if (-not (Test-Path $built)) { throw "No $built." }
        $info = (Get-Item $built).VersionInfo
        if ($info.ProductVersion -ne $version) { throw "$name says version $($info.ProductVersion), Cargo.toml $version (an old build?)." }
        if ($info.CompanyName -ne $Publisher) { throw "$name does not name $Publisher in its properties." }
        Copy-Item $built $stage
        $staged += (Join-Path $stage $name)
    }
    Write-Host "== no paths of this machine in the programs"
    python -I $paths check @staged
    if ($LASTEXITCODE -ne 0) { throw "A program carries paths of this machine, or was not built with --remap-path-prefix (exe_paths.py, exit code $LASTEXITCODE)." }
    $stageNotices = Join-Path $stage "THIRD-PARTY-NOTICES.txt"
    Copy-Item $notices $stageNotices

    # 3. The programs' signatures.
    if (-not $Test) {
        foreach ($file in $staged) {
            Write-Host "== signing $(Split-Path $file -Leaf)"
            pwsh -NoProfile -File $sign -Files $file
            if ($LASTEXITCODE -ne 0) { throw "Signing $(Split-Path $file -Leaf) did not pass." }
        }
    }

    # 4. The installer.
    Write-Host "== the installer"
    if (-not (Test-Path $iscc)) { throw "No Inno Setup: $iscc (dev\release\tools\README.md)." }
    $more = @()
    if (-not $placeholder) {
        # UTF-8 with a BOM and CRLF, which is what the wizard's page reads.
        $stageLicence = Join-Path $stage "LICENSE.txt"
        [IO.File]::WriteAllText($stageLicence, ($licenceText -replace "`r?`n", "`r`n"), [Text.UTF8Encoding]::new($true))
        $more += "/DLicenseFile=$stageLicence"
    }
    if ($Test) {
        $more += "/DTestInstall"
    } else {
        # No quotes round the path: PowerShell would hand them to ISCC as \".
        if ($sign -match '\s') { throw "The path of sign.ps1 has a space in it: $sign" }
        $more += "/Simapbrosign=pwsh -NoProfile -File $sign -Files `$f"
    }
    & $iscc "/DAppVersion=$version" "/DNumVersion=$numVersion" "/DSourceApp=$($staged[0])" "/DSourceCli=$($staged[1])" `
        "/DNoticesFile=$stageNotices" "/DOutputDir=$outDir" @more $iss
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed (exit code $LASTEXITCODE)." }
    $setupName = if ($Test) { "imapbro-$version-setup-test.exe" } else { "imapbro-$version-setup.exe" }
    $setup = Join-Path $outDir $setupName
    if (-not (Test-Path $setup)) { throw "No installer: $setup" }

    # 5. Every signature once more, one file a call, and the sums.
    if (-not $Test) {
        foreach ($file in @($setup) + $staged) {
            pwsh -NoProfile -File $sign -VerifyOnly -Files $file
            if ($LASTEXITCODE -ne 0) { throw "The signature of $(Split-Path $file -Leaf) did not pass the check." }
        }
    }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $setup).Hash.ToLowerInvariant()
    Set-Content -LiteralPath (Join-Path $outDir "SHA256SUMS.txt") -Value "$hash  $setupName" -Encoding ascii -NoNewline
    $note = if ($dirty) { " (WITH CHANGES NOT COMMITTED)" } else { "" }
    $google = if ($env:IMAPBRO_BUILD_GOOGLE_CLIENT_ID) { "built in" } else { "none" }
    Set-Content -LiteralPath (Join-Path $outDir "build.txt") -Encoding utf8 -Value @(
        "version=$version", "commit=$commit$note", "built=$(Get-Date -Format s)",
        "setup=$setupName", "sha256=$hash", "signed=$(if ($Test) { 'no' } else { 'yes' })",
        "licence_page=$(if ($placeholder) { 'off' } else { 'on' })",
        "notices_sha256=$((Get-FileHash -Algorithm SHA256 -LiteralPath $stageNotices).Hash.ToLowerInvariant())",
        "google_registration=$google", "path_remap=$(if ($NoBuild) { 'not known' } else { 'on' })")
    if ($Test) {
        Set-Content -LiteralPath (Join-Path $outDir $DoNot) -Encoding utf8 -Value "A trial (-Test): not signed, a test installation. Never to be given to anyone."
    } else {
        Remove-Item -LiteralPath (Join-Path $outDir $DoNot)
    }
    Write-Host "Done: $setup"
    Write-Host "SHA-256: $hash"
} catch {
    Fail $outDir $_.Exception.Message
}
