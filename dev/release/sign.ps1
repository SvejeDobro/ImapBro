param(
    # The files to sign (the two programs, the installer).
    [Parameter(Mandatory = $true)][string[]]$Files,
    # Only check the signatures (signtool verify /pa); sign nothing.
    [switch]$VerifyOnly
)
# Signs a release with Azure Artifact Signing, as the publisher
# "Sve je dobro j.d.o.o.", and checks every signature it made.
#
# Which account, profile and app registration is said by
# dev\release\signing.local.json or the environment (config.ps1); the
# secret of the app registration is in Credential Manager
# (set-signing-secret.ps1). This script reads it and hands it to the
# signtool process alone, through that process's environment
# (AZURE_CLIENT_SECRET): never on a command line, in a file, a log or
# anything printed. What signtool prints is cleaned of it besides. The
# metadata file (no secrets, temporary) allows EnvironmentCredential only.
#
# The tools are in dev\release\tools, which is not checked in (README.md
# there says where each came from and how it was verified):
#   artifact-signing-1.0.151   NuGet Microsoft.ArtifactSigning.Client
#   signtool.exe               Windows SDK 10.0.26100 (10.0.22621.755 at least)
#
# Run: pwsh -File dev\release\sign.ps1 -Files <file> [...]
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "config.ps1")
$WarnDays = 30

if (-not (Test-Path $SignTool)) { throw "No signtool: $SignTool (Windows SDK 10.0.26100)." }
$stVersion = [version](Get-Item $SignTool).VersionInfo.ProductVersion
if ($stVersion -lt [version]"10.0.22621.755") { throw "signtool $stVersion is too old (10.0.22621.755 at least)." }
foreach ($file in $Files) { if (-not (Test-Path -LiteralPath $file)) { throw "No such file: $file" } }

function Invoke-Tool([string]$exe, [string[]]$arguments, [hashtable]$environment, [string]$secret) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new($exe)
    foreach ($a in $arguments) { $psi.ArgumentList.Add($a) }
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($k in $environment.Keys) { $psi.Environment[$k] = $environment[$k] }
    $p = [System.Diagnostics.Process]::Start($psi)
    $errTask = $p.StandardError.ReadToEndAsync()
    $out = $p.StandardOutput.ReadToEnd()
    $p.WaitForExit()
    $text = $out + $errTask.Result
    if ($secret) { $text = $text.Replace($secret, "***") }
    [pscustomobject]@{ Code = $p.ExitCode; Text = $text }
}

if (-not $VerifyOnly) {
    $config = Get-SigningConfig
    if (-not (Test-Path $SigningDlib)) { throw "No dlib: $SigningDlib" }
    $dlibSig = Get-AuthenticodeSignature $SigningDlib
    if ($dlibSig.Status -ne "Valid" -or $dlibSig.SignerCertificate.Subject -notmatch "O=Microsoft Corporation") {
        throw "The dlib has no valid signature of Microsoft: $($dlibSig.Status)."
    }

    Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class IbSignCred {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  struct CREDENTIAL { public int Flags; public int Type; public string TargetName; public string Comment;
    public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten; public int CredentialBlobSize; public IntPtr CredentialBlob;
    public int Persist; public int AttributeCount; public IntPtr Attributes; public string TargetAlias; public string UserName; }
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool CredRead(string target, int type, int flags, out IntPtr cred);
  [DllImport("advapi32.dll")]
  static extern void CredFree(IntPtr cred);
  public static string Comment(string target) {
    IntPtr p;
    if (!CredRead(target, 1, 0, out p)) return null;
    try { return ((CREDENTIAL)Marshal.PtrToStructure(p, typeof(CREDENTIAL))).Comment ?? ""; }
    finally { CredFree(p); }
  }
  public static string Secret(string target) {
    IntPtr p;
    if (!CredRead(target, 1, 0, out p)) return null;
    try {
      var c = (CREDENTIAL)Marshal.PtrToStructure(p, typeof(CREDENTIAL));
      var bytes = new byte[c.CredentialBlobSize];
      Marshal.Copy(c.CredentialBlob, bytes, 0, bytes.Length);
      try { return System.Text.Encoding.Unicode.GetString(bytes); }
      finally { Array.Clear(bytes, 0, bytes.Length); }
    } finally { CredFree(p); }
  }
}
"@

    # When the secret runs out: a warning 30 days before, a stop after.
    $target = $config.credential_target
    $comment = [IbSignCred]::Comment($target)
    if ($null -eq $comment) { throw "Credential Manager has no entry $target (dev\release\set-signing-secret.ps1)." }
    if ($comment -match '^expires=(\d{4}-\d{2}-\d{2})$') {
        $expires = [datetime]::ParseExact($Matches[1], "yyyy-MM-dd", $null)
        $days = [int][math]::Floor(($expires - (Get-Date).Date).TotalDays)
        if ($days -lt 0) { throw "The secret ran out on $($expires.ToString('yyyy-MM-dd')). Make a new one and run set-signing-secret.ps1." }
        if ($days -le $WarnDays) { Write-Warning "The secret runs out in $days days ($($expires.ToString('yyyy-MM-dd'))). Make a new one and run set-signing-secret.ps1." }
    } else {
        Write-Warning "The entry $target does not say when the secret runs out."
    }

    $metadata = Join-Path ([IO.Path]::GetTempPath()) ("imapbro-sign-" + [guid]::NewGuid().ToString("N") + ".json")
    @{
        Endpoint               = $config.endpoint
        CodeSigningAccountName = $config.account
        CertificateProfileName = $config.profile
        ExcludeCredentials     = @("ManagedIdentityCredential", "WorkloadIdentityCredential",
            "SharedTokenCacheCredential", "VisualStudioCredential", "VisualStudioCodeCredential",
            "AzureCliCredential", "AzurePowerShellCredential", "AzureDeveloperCliCredential",
            "InteractiveBrowserCredential")
    } | ConvertTo-Json | Set-Content -LiteralPath $metadata -Encoding utf8
    $secret = [IbSignCred]::Secret($target)
    try {
        if ([string]::IsNullOrWhiteSpace($secret)) { throw "The entry $target holds no secret." }
        $toolEnv = @{ AZURE_CLIENT_ID = $config.client_id; AZURE_TENANT_ID = $config.tenant_id; AZURE_CLIENT_SECRET = $secret }
        foreach ($file in $Files) {
            $r = Invoke-Tool $SignTool @("sign", "/v", "/fd", "SHA256", "/tr", $SigningTimestamp, "/td", "SHA256",
                "/dlib", $SigningDlib, "/dmdf", $metadata, $file) $toolEnv $secret
            Write-Host $r.Text
            if ($r.Code -ne 0) { throw "Signing failed ($file, exit code $($r.Code))." }
        }
    } finally {
        $secret = $null
        Remove-Item -LiteralPath $metadata -ErrorAction SilentlyContinue
    }
}

# The check: a chain to a trusted root (/pa), a timestamp, and the publisher.
foreach ($file in $Files) {
    $r = Invoke-Tool $SignTool @("verify", "/pa", "/v", $file) @{} $null
    Write-Host $r.Text
    if ($r.Code -ne 0) { throw "signtool verify /pa did not pass ($file)." }
    $sig = Get-AuthenticodeSignature -LiteralPath $file
    if ($sig.Status -ne "Valid") { throw "The signature is not valid ($file): $($sig.Status)." }
    if ($sig.SignerCertificate.Subject -notmatch [regex]::Escape("O=$SigningPublisher") -and
        $sig.SignerCertificate.Subject -notmatch [regex]::Escape("O=`"$SigningPublisher`"")) {
        throw "The publisher is not $SigningPublisher ($file): $($sig.SignerCertificate.Subject)."
    }
    if (-not $sig.TimeStamperCertificate) { throw "No timestamp ($file)." }
    Write-Host "OK: $file · $($sig.SignerCertificate.Subject) · timestamp: $($sig.TimeStamperCertificate.Subject)"
}
