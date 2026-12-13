param(
    [Parameter(Mandatory)][string] $App,
    [Parameter(Mandatory)][string] $Output,
    [string] $Version = '1.0.0'
)
$ErrorActionPreference = 'Stop'
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Invalid product version: $Version" }
$appPath = (Resolve-Path -LiteralPath $App).Path
$outPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
New-Item -ItemType Directory -Path (Split-Path -Parent $outPath) -Force | Out-Null
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("splitdns-webview2-" + [guid]::NewGuid() + ".exe")
try {
    Invoke-WebRequest -Uri 'https://go.microsoft.com/fwlink/p/?LinkId=2124703' -OutFile $tmp
    $signature = Get-AuthenticodeSignature -LiteralPath $tmp
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(?:^|,\s*)O=Microsoft Corporation(?:,|$)') {
        throw 'Cannot verify Microsoft signature on the WebView2 bootstrapper.'
    }
    $nsis = Get-Command makensis.exe -ErrorAction SilentlyContinue
    $path = if ($nsis) { $nsis.Source } else { Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe' }
    & $path "/DAPP_EXE=$appPath" "/DOUT_EXE=$outPath" "/DWEBVIEW_SETUP=$tmp" "/DPRODUCT_VERSION=$Version" (Join-Path $PSScriptRoot 'splitdns.nsi')
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $outPath)) { throw 'NSIS failed to produce an installer.' }
} finally {
    Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
}
