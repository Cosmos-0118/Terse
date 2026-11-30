# Downloads Microsoft's Evergreen WebView2 Runtime bootstrapper (MicrosoftEdgeWebview2Setup.exe,
# about 2 MB), checks that it carries a valid Microsoft Authenticode signature, and prints its path.
# The installer embeds it and runs it only on PCs that do not have the runtime yet.
#   pwsh scripts/fetch-webview2.ps1 -OutDir artifacts/deps

param(
    [string]$OutDir = 'artifacts/deps'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Microsoft's permanent link for the Evergreen bootstrapper (redistributable with apps).
$url = 'https://go.microsoft.com/fwlink/p/?LinkId=2124703'

New-Item -ItemType Directory -Force $OutDir | Out-Null
$path = Join-Path (Resolve-Path $OutDir).Path 'MicrosoftEdgeWebview2Setup.exe'

if (-not (Test-Path $path)) {
    $tmp = "$path.download"
    for ($attempt = 1; ; $attempt++) {
        try {
            Invoke-WebRequest -Uri $url -OutFile $tmp -UseBasicParsing
            break
        } catch {
            if ($attempt -ge 3) { throw "Could not download the WebView2 bootstrapper: $_" }
            Start-Sleep -Seconds (5 * $attempt)
        }
    }
    Move-Item $tmp $path -Force
}

$sig = Get-AuthenticodeSignature -FilePath $path
if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
    Remove-Item $path -Force
    throw "WebView2 bootstrapper signature check failed: $($sig.Status) $($sig.StatusMessage)"
}

Write-Host "WebView2 bootstrapper: $path ($([math]::Round((Get-Item $path).Length / 1MB, 2)) MB, signed by $($sig.SignerCertificate.Subject))"
$path
