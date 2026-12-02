# What the signing scripts need to know about the owner's signing account.
# None of it is in the repository, which is public: it is read from
# dev\release\signing.local.json (not checked in), and a variable of the
# environment named IMAPBRO_SIGN_<NAME> comes before the file.
#
#   {
#     "endpoint":          "https://<region>.codesigning.azure.net",
#     "account":           "<Artifact Signing account>",
#     "profile":           "<certificate profile>",
#     "client_id":         "<application (client) id of the app registration>",
#     "tenant_id":         "<directory (tenant) id>",
#     "credential_target": "<name of the entry in Credential Manager>"
#   }
#
# The secret itself is in none of these: it is in Credential Manager under
# `credential_target`, put there by set-signing-secret.ps1.
$SigningPublisher = "Sve je dobro j.d.o.o."
$SigningTimestamp = "http://timestamp.acs.microsoft.com"
$SigningTools = Join-Path $PSScriptRoot "tools"
$SigningDlib = Join-Path $SigningTools "artifact-signing-1.0.151\bin\x64\Azure.CodeSigning.Dlib.dll"
$SignTool = "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe"

function Get-SigningConfig {
    $file = Join-Path $PSScriptRoot "signing.local.json"
    $read = if (Test-Path -LiteralPath $file) { Get-Content -LiteralPath $file -Raw -Encoding utf8 | ConvertFrom-Json } else { $null }
    $config = @{}
    foreach ($name in @("endpoint", "account", "profile", "client_id", "tenant_id", "credential_target")) {
        $value = [Environment]::GetEnvironmentVariable("IMAPBRO_SIGN_" + $name.ToUpperInvariant())
        if (-not $value -and $read) { $value = $read.$name }
        if ([string]::IsNullOrWhiteSpace($value)) {
            throw "The signing account is not described: '$name' is in neither $file nor IMAPBRO_SIGN_$($name.ToUpperInvariant()) (see dev\release\config.ps1)."
        }
        $config[$name] = "$value".Trim()
    }
    return $config
}
