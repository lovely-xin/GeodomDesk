# Used by the Desk and Link Windows builders on disposable runners.
$ErrorActionPreference = 'Stop'
# SHA-256 from flutter_infra_release/releases/releases_windows.json.
$expected = 'b8a7485acd3c6fb23a76b7ac09f89e8d93d62fbff7147c6f5f8c5686d949eeac'
$url = "https://storage.googleapis.com/flutter_infra_release/releases/stable/windows/flutter_windows_$($env:FLUTTER_VERSION)-stable.zip"
$archive = Join-Path $env:RUNNER_TEMP 'flutter-sdk.zip'
$root = Join-Path $env:RUNNER_TEMP 'flutter'
curl.exe --fail --silent --show-error --location --proto '=https' --retry 4 --output $archive $url
if ($LASTEXITCODE -ne 0) { throw 'Flutter SDK download failed' }
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expected) { throw 'Flutter SDK digest mismatch' }
# Windows ships libarchive's tar.exe. Git Bash may not have unzip.
& "$env:SystemRoot\System32\tar.exe" -xf $archive -C $env:RUNNER_TEMP
if ($LASTEXITCODE -ne 0) { throw 'Flutter SDK extraction failed' }
Remove-Item -LiteralPath $archive
foreach ($file in 'bin/flutter.bat', 'bin/cache/dart-sdk/bin/dart.exe', 'bin/internal/engine.version') {
  if (!(Test-Path -LiteralPath (Join-Path $root $file) -PathType Leaf)) { throw "Missing Flutter SDK file $file" }
}
"FLUTTER_ROOT=$root" >> $env:GITHUB_ENV
"$root\bin" >> $env:GITHUB_PATH
"$root\bin\cache\dart-sdk\bin" >> $env:GITHUB_PATH
