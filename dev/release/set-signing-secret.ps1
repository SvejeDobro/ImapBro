param(
    # Only say whether the entry is there and when the secret runs out. The
    # secret is not read into anything that is printed, and is never shown.
    [switch]$Check,
    # A check of this script that asks nothing: a made-up secret under an
    # entry of its own is written, read, compared and removed.
    [switch]$SelfTest
)
# Puts the secret of the app registration that signs releases (Entra ID;
# Azure Artifact Signing) into Credential Manager, under the entry that
# dev\release\signing.local.json names (config.ps1). It is typed into a
# hidden prompt: it passes through no conversation and no command line,
# stays in no shell history, and this script prints it and writes it
# nowhere else. The day it runs out is kept with it, so that a release can
# warn 30 days before.
#
# Run: pwsh -File dev\release\set-signing-secret.ps1
#      pwsh -File dev\release\set-signing-secret.ps1 -Check
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "config.ps1")
$Real = if ($SelfTest) { "ImapBro-release-signing" } else { (Get-SigningConfig).credential_target }
$Target = if ($SelfTest) { "$Real-selftest" } else { $Real }
# The self-test must never write or remove a real entry.
if ($SelfTest -and $Target -notmatch '-selftest$') { throw "The self-test would write into a real entry. Stopped." }
$User = "Release signing"
$WarnDays = 30

Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class IbSigningCred {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct CREDENTIAL { public int Flags; public int Type; public string TargetName; public string Comment;
    public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten; public int CredentialBlobSize; public IntPtr CredentialBlob;
    public int Persist; public int AttributeCount; public IntPtr Attributes; public string TargetAlias; public string UserName; }
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool CredWrite(ref CREDENTIAL cred, int flags);
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool CredRead(string target, int type, int flags, out IntPtr cred);
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool CredDelete(string target, int type, int flags);
  [DllImport("advapi32.dll")]
  static extern void CredFree(IntPtr cred);
  public static void Write(string target, string user, string comment, string secret) {
    var bytes = System.Text.Encoding.Unicode.GetBytes(secret);
    var blob = Marshal.AllocHGlobal(bytes.Length);
    try {
      Marshal.Copy(bytes, 0, blob, bytes.Length);
      var c = new CREDENTIAL { Type = 1, TargetName = target, UserName = user, Comment = comment,
        CredentialBlob = blob, CredentialBlobSize = bytes.Length, Persist = 2 };
      if (!CredWrite(ref c, 0)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
    } finally {
      for (int i = 0; i < bytes.Length; i++) { Marshal.WriteByte(blob, i, 0); bytes[i] = 0; }
      Marshal.FreeHGlobal(blob);
    }
  }
  // The entry's comment (the day the secret runs out); null if there is no
  // entry. Never the secret.
  public static string Comment(string target) {
    IntPtr p;
    if (!CredRead(target, 1, 0, out p)) return null;
    try { return ((CREDENTIAL)Marshal.PtrToStructure(p, typeof(CREDENTIAL))).Comment ?? ""; }
    finally { CredFree(p); }
  }
  // For the self-test only: whether the stored secret is the given one.
  public static bool SecretEquals(string target, string expected) {
    IntPtr p;
    if (!CredRead(target, 1, 0, out p)) return false;
    try {
      var c = (CREDENTIAL)Marshal.PtrToStructure(p, typeof(CREDENTIAL));
      var bytes = new byte[c.CredentialBlobSize];
      Marshal.Copy(c.CredentialBlob, bytes, 0, bytes.Length);
      return System.Text.Encoding.Unicode.GetString(bytes) == expected;
    } finally { CredFree(p); }
  }
  public static void Delete(string target) { CredDelete(target, 1, 0); }
}
"@

# No [string] on the parameter: PowerShell would turn $null (no entry) into
# "" and report an entry without a date.
function Expiry-Report($comment) {
    if ($null -eq $comment) { return "There is no entry $Target." }
    if ($comment -notmatch '^expires=(\d{4}-\d{2}-\d{2})$') { return "The entry $Target is there, without the day the secret runs out." }
    $expires = [datetime]::ParseExact($Matches[1], "yyyy-MM-dd", $null)
    $days = [int][math]::Floor(($expires - (Get-Date).Date).TotalDays)
    $when = $expires.ToString("yyyy-MM-dd")
    if ($days -lt 0) { return "WARNING: the secret ran out on $when. Make a new one in the portal and run this again." }
    if ($days -le $WarnDays) { return "WARNING: the secret runs out in $days days ($when). Make a new one in the portal and run this again." }
    return "The entry $Target is there; the secret runs out on $when (in $days days)."
}

function Parse-Date([string]$text) {
    $text = $text.Trim().TrimEnd(".")
    foreach ($format in @("d.M.yyyy", "dd.MM.yyyy", "yyyy-MM-dd")) {
        $parsed = [datetime]::MinValue
        if ([datetime]::TryParseExact($text, $format, [Globalization.CultureInfo]::InvariantCulture,
                [Globalization.DateTimeStyles]::None, [ref]$parsed)) { return $parsed }
    }
    throw "Not a date: '$text' (for example 2027-11-11 or 11.11.2027.). Nothing was stored."
}

if ($Check) {
    Write-Host (Expiry-Report ([IbSigningCred]::Comment($Target)))
    exit 0
}

if ($SelfTest) {
    $secret = "selftest~" + [guid]::NewGuid().ToString("N")
    $expires = (Get-Date).Date.AddDays(10)
} else {
    Write-Host "The secret of the app registration that signs releases (Value under Certificates & secrets)."
    $secure = Read-Host -AsSecureString -Prompt "Secret (not shown as you type)"
    $secret = [System.Net.NetworkCredential]::new("", $secure).Password.Trim()
    if ($secret.Length -lt 20 -or $secret -match '\s') {
        throw "That does not look like a secret (too short, or with a space). Nothing was stored."
    }
    $expires = Parse-Date (Read-Host -Prompt "The day the secret runs out (for example 2027-11-11)")
    if ($expires -le (Get-Date).Date) { throw "That day is in the past. Nothing was stored." }
}
$comment = "expires=" + $expires.ToString("yyyy-MM-dd")

if ($SelfTest) {
    try {
        [IbSigningCred]::Write($Target, $User, $comment, $secret)
        $ok = [IbSigningCred]::SecretEquals($Target, $secret)
        $report = Expiry-Report ([IbSigningCred]::Comment($Target))
    } finally {
        [IbSigningCred]::Delete($Target)
    }
    $gone = $null -eq [IbSigningCred]::Comment($Target)
    $missing = Expiry-Report ([IbSigningCred]::Comment($Target))
    if (-not $ok -or -not $gone -or $report -notmatch "WARNING: the secret runs out in 10 days" -or
            $missing -notmatch "^There is no entry") {
        throw "The self-test failed (written $ok, removed $gone, expiry '$report', without an entry '$missing')."
    }
    Write-Host "The self-test passed."
    exit 0
}
[IbSigningCred]::Write($Target, $User, $comment, $secret)
$secret = $null
Write-Host "Stored in Credential Manager: $Target"
Write-Host (Expiry-Report ([IbSigningCred]::Comment($Target)))
