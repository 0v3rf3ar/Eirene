param([Parameter(Mandatory)][string]$Path)
$ErrorActionPreference = 'Stop'
$signature = Get-AuthenticodeSignature -LiteralPath $Path
if ($signature.Status -ne 'Valid' -or !$signature.TimeStamperCertificate) {
    throw "Invalid or missing timestamped signature on $Path ($($signature.StatusMessage))"
}
$publisher = $signature.SignerCertificate.GetNameInfo('SimpleName', $false)
if ($publisher -cne 'SignPath Foundation') {
    throw "Unexpected publisher on $Path ($publisher)"
}
