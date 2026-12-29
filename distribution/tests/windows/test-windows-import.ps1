param(
  [Parameter(Mandatory=$true)][string]$Client,
  [Parameter(Mandatory=$true)][string]$BuildConfig
)
$ErrorActionPreference='Stop'
if($env:GITHUB_ACTIONS -cne 'true'){throw 'Run import fixtures only on a disposable GitHub Actions runner'}
$config=Get-Content -LiteralPath $BuildConfig -Raw | ConvertFrom-Json
$source=Join-Path $env:APPDATA 'RustDesk\config'
$target=Join-Path $env:APPDATA 'GeodomDesk\config'
$null=New-Item -ItemType Directory -Path (Join-Path $source 'peers') -Force
Set-Content -LiteralPath (Join-Path $source 'RustDesk2.toml') -Encoding utf8 -Value ('[options]'+"`n"+'key = "'+$config.server.key+'"')
Set-Content -LiteralPath (Join-Path $source 'RustDesk_local.toml') -Encoding utf8 -Value 'fav = ["111333555", "111333556@different-host"]'
Set-Content -LiteralPath (Join-Path $source 'peers\111333555.toml') -Encoding utf8 -Value @'
password = [1, 2, 3]
[info]
hostname = "ImportFixture"
platform = "Windows"
[options]
alias = "Matching server"
'@
Set-Content -LiteralPath (Join-Path $source 'peers\111333556@different-host.toml') -Encoding utf8 -Value @'
[options]
other-server-key = "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI="
'@
$local=Join-Path $target 'GeodomDesk_local.toml'
$matched=Join-Path $target 'peers\111333555.toml'
$unmatched=Join-Path $target 'peers\111333556@different-host.toml'
function Stop-ImportClients {
  # Close the test user's tray too before editing an on-disk crash fixture.
  # A surviving tray can otherwise save its older LocalConfig over that fixture.
  $identity=[Security.Principal.WindowsIdentity]::GetCurrent().Name
  Get-Process -Name GeodomDesk -IncludeUserName -ErrorAction SilentlyContinue |
    Where-Object {$_.UserName -eq $identity} | Stop-Process -Force
}
function Start-ImportFixture {
  $process=Start-Process -FilePath $Client -WindowStyle Hidden -PassThru
  try {
    for($i=0;$i -lt 45;$i++) {
      if((Test-Path -LiteralPath $local) -and (Get-Content -LiteralPath $local -Raw) -match 'geodomdesk-initial-import\s*=\s*["\x27]Y["\x27]'){return}
      if($process.HasExited){throw 'Client exited before first-run initialization'}
      Start-Sleep -Seconds 1
    }
    $state=if(Test-Path -LiteralPath $local){
      (Select-String -LiteralPath $local -Pattern '^geodomdesk-initial-import\s*=').Line
    }else{'Local user configuration was not created'}
    throw "First-run import did not complete: $state"
  } finally {
    if(-not $process.HasExited){Stop-Process -Id $process.Id -Force}
    Stop-ImportClients
  }
}
Start-ImportFixture
if(-not (Test-Path -LiteralPath $matched) -or (Test-Path -LiteralPath $unmatched)){throw 'First-run import did not enforce the ID-server public key'}
$peer=Get-Content -LiteralPath $matched -Raw
if($peer -notmatch 'password\s*=\s*\[\s*48,\s*48,' -or $peer -notmatch 'Matching server'){throw 'Saved connection password was not imported into encrypted storage or its alias was lost'}
$settings=Get-Content -LiteralPath $local -Raw
if($settings -notmatch '111333555' -or $settings -match '111333556'){throw 'Favorites were not filtered with device records'}
# Later source changes must not silently import again on an ordinary restart.
Set-Content -LiteralPath (Join-Path $source 'peers\111333557.toml') -Encoding utf8 -Value @'
[info]
hostname = "Late fixture"
platform = "Windows"
'@
$process=Start-Process -FilePath $Client -WindowStyle Hidden -PassThru
try {
  Start-Sleep -Seconds 8
  if(Test-Path -LiteralPath (Join-Path $target 'peers\111333557.toml')){throw 'First-run import repeated on restart'}
} finally {
  if(-not $process.HasExited){Stop-Process -Id $process.Id -Force}
  Stop-ImportClients
}
Write-Output 'First-run same-server import, encrypted connection passwords, favorites and one-time initialization verified.'
# A pending migration resumes even after some device files were already written.
Set-Content -LiteralPath $matched -Encoding utf8 -Value ((Get-Content -LiteralPath $matched -Raw).Replace('Matching server','Retained alias'))
$retained=Get-Content -LiteralPath $matched -Raw
Set-Content -LiteralPath (Join-Path $source 'peers\111333558.toml') -Encoding utf8 -Value "password = [4,5,6]`n[info]`nplatform = 'Windows'`n"
$emptyPassword=Join-Path $target 'peers\111333558.toml'
$damaged=Join-Path $target 'peers\111333559.toml'
Set-Content -LiteralPath (Join-Path $source 'peers\111333559.toml') -Encoding utf8 -Value "password = [7,8,9]"
Set-Content -LiteralPath $damaged -Encoding utf8 -Value "[options]`nalias = 'Retain on error'`ninvalid = ["
$beforeImport=(Get-FileHash -LiteralPath $damaged -Algorithm SHA256).Hash
Set-Content -LiteralPath $emptyPassword -Encoding utf8 -Value "password = []`n[info]`nplatform = 'Windows'`n[options]`nalias = 'Preserved metadata'`n"
Set-Content -LiteralPath $local -Encoding utf8 -Value ((Get-Content -LiteralPath $local -Raw) -replace '(geodomdesk-initial-import\s*=\s*)["\x27]Y["\x27]','$1"pending"')
if((Get-Content -LiteralPath $local -Raw) -notmatch 'geodomdesk-initial-import\s*=\s*["\x27]pending["\x27]'){throw 'Interrupted migration fixture was not staged'}
Start-ImportFixture
if(-not (Test-Path -LiteralPath (Join-Path $target 'peers\111333557.toml'))){throw 'Interrupted migration did not resume'}
if((Get-Content -LiteralPath $matched -Raw) -cne $retained){throw 'Resumed migration overwrote an existing record or password'}
if((Get-FileHash -LiteralPath $damaged -Algorithm SHA256).Hash -ne $beforeImport){throw 'Import overwrote an unreadable device record'}
$filled=Get-Content -LiteralPath $emptyPassword -Raw
if($filled -notmatch 'password\s*=\s*\[\s*48,\s*48,' -or $filled -notmatch 'Preserved metadata'){throw 'Existing empty password was not filled while preserving metadata'}
Write-Output 'Interrupted first-run import resumes without overwriting existing user data.'
