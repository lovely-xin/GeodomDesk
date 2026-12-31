param(
  [Parameter(Mandatory=$true)][string]$Package,
  [Parameter(Mandatory=$true)][string]$BuildConfig
)
$ErrorActionPreference='Stop'
if($env:GITHUB_ACTIONS -cne 'true'){throw 'Run this installation check only on a disposable GitHub Actions runner'}
$config=Get-Content -LiteralPath $BuildConfig -Raw | ConvertFrom-Json
$installed=Join-Path $env:ProgramFiles 'GeodomDesk\GeodomDesk.exe'
function Invoke-Package([string]$File=$Package,[string[]]$Options=@(),[switch]$Update,[switch]$ExpectFailure) {
  $arguments=if($Update){'--update'}else{@('--silent-install')+$Options}
  $process=Start-Process -FilePath (Resolve-Path -LiteralPath $File).Path -ArgumentList $arguments -WindowStyle Hidden -PassThru
  try {
    if(-not $process.WaitForExit(180000)){throw "Installation timed out ($arguments)"}
    if(($process.ExitCode -ne 0) -ne $ExpectFailure.IsPresent){
      throw "Unexpected installation exit code ($arguments): $($process.ExitCode)"
    }
  } finally {$process.Dispose()}
}
# SCM can report Running before the per-session host starts listening.
# A readiness check must not open a connection as the PowerShell process.
Add-Type -Namespace GeodomDesk.Tests -Name HostPipe -MemberDefinition @"
[System.Runtime.InteropServices.DllImport("kernel32.dll", ExactSpelling=true, CharSet=System.Runtime.InteropServices.CharSet.Unicode, SetLastError=true)]
public static extern bool WaitNamedPipeW(string name, uint timeout);
"@
function Wait-HostPipe {
  $timer=[Diagnostics.Stopwatch]::StartNew()
  do {
    if([GeodomDesk.Tests.HostPipe]::WaitNamedPipeW('\\.\pipe\GeodomDesk\query',250)){return}
    $code=[Runtime.InteropServices.Marshal]::GetLastWin32Error()
    # A missing pipe returns immediately, even with a timeout.
    if($code -notin 2,121,231){throw "Could not check the host pipe (Windows error $code)"}
    Start-Sleep -Milliseconds 100
  } while($timer.Elapsed.TotalSeconds -lt 30)
  throw "Host was not ready within 30 seconds (Windows error $code)"
}
$installKey='Registry::HKEY_CLASSES_ROOT\.geodomdesk'
$hostConfig=Join-Path $env:windir 'ServiceProfiles\LocalService\AppData\Roaming\GeodomDesk\config\GeodomDesk.toml'
function Read-HostId {
  for($i=0;$i -lt 15;$i++) {
    if(Test-Path -LiteralPath $hostConfig) {
      $content=Get-Content -LiteralPath $hostConfig -Raw
      if($content -match '(?m)^default_id\s*=\s*["\x27]([0-9]{6,10})["\x27]'){return $Matches[1]}
    }
    Start-Sleep -Seconds 1
  }
  throw 'The host service did not persist its default ID'
}
function Invoke-Client([string[]]$ClientArgs) {
  $start=[Diagnostics.ProcessStartInfo]::new()
  $start.FileName=$installed
  $start.UseShellExecute=$false
  $start.CreateNoWindow=$true
  $start.RedirectStandardOutput=$true
  $start.RedirectStandardError=$true
  foreach($argument in $ClientArgs){$start.ArgumentList.Add($argument)}
  $client=[Diagnostics.Process]::Start($start)
  try {
    $output=$client.StandardOutput.ReadToEndAsync()
    $errors=$client.StandardError.ReadToEndAsync()
    if(-not $client.WaitForExit(15000)){$client.Kill();throw "Native CLI timed out: $($ClientArgs[0])"}
    $text=$output.GetAwaiter().GetResult().Trim()
    $null=$errors.GetAwaiter().GetResult()
    if($client.ExitCode -ne 0){throw "Native CLI failed: $($ClientArgs[0])"}
    return $text
  } finally {$client.Dispose()}
}
$baseline=$env:PREVIOUS_INSTALLER
$priorId=$null
if($baseline){Invoke-Package -File $baseline -Options @('printer=1')}
else{Invoke-Package -Options @('printer=1')}
try {
  for($i=0;$i -lt 120;$i++) {
    $service=Get-Service -Name 'GeodomDesk' -ErrorAction SilentlyContinue
    if((Test-Path -LiteralPath $installed) -and $service -and $service.Status -eq 'Running'){break}
    Start-Sleep -Seconds 1
  }
  if(-not (Test-Path -LiteralPath $installed) -or -not $service -or $service.Status -ne 'Running'){throw 'Native installation did not create the GeodomDesk application and running service'}
  Wait-HostPipe
  if($baseline) {
    # Earlier launchers returned before the extracted installer had exited.
    $installer=Get-CimInstance Win32_Process -Filter "Name='GeodomDesk.exe'" |
      Where-Object { $_.CommandLine -match '--silent-install' }
    foreach($process in $installer){
      $pending=Get-Process -Id $process.ProcessId -ErrorAction SilentlyContinue
      if($pending -and -not $pending.WaitForExit(120000)){throw 'Previous installer is still running'}
    }
    $priorId=Read-HostId
    if((Invoke-Client -ClientArgs @('--get-id')) -cne $priorId){throw 'Previous client ID does not match the service default'}
    $priorVersion=[Diagnostics.FileVersionInfo]::GetVersionInfo($installed).ProductVersion
    Invoke-Package -Update
    Wait-HostPipe
  }
  $info=[Diagnostics.FileVersionInfo]::GetVersionInfo($installed)
  Write-Output ('Installed native client: {0} {1}' -f $info.ProductName,$info.ProductVersion)
  $expectedVersion="$($config.version)+$env:BUILD_NUMBER"
  if($info.ProductName -cne 'GeodomDesk' -or $info.ProductVersion -cne $expectedVersion){throw 'Installed application identity or version mismatch'}
  function Read-Option([string]$Name) {return Invoke-Client -ClientArgs @('--option',$Name)}
  $appRoot=Split-Path -Parent $installed
  $compareBundle=Join-Path $PSScriptRoot 'compare-windows-bundle.ps1'
  $staged=Join-Path $PSScriptRoot '..\..\..\source\flutter\build\windows\x64\runner\Release'
  & $compareBundle -Staged $staged -Installed $appRoot
  $cli=Join-Path $appRoot 'geodomdesk-cli.exe'
  # The runner's --version omits the revision used by the update channel.
  $expectedRelease="GeodomDesk $($config.version)-r$env:BUILD_NUMBER"
  $coreVersion=Invoke-Client -ClientArgs @('--terminal-cli','--version')
  if($coreVersion -cne $expectedRelease){throw "Installed core version mismatch: $coreVersion, expected $expectedRelease"}
  $cliVersion=(& $cli --version | Out-String).Trim()
  if($LASTEXITCODE -ne 0 -or $cliVersion -cne $expectedRelease){throw "Installed terminal CLI version mismatch: $cliVersion, expected $expectedRelease"}
  $helpText=(& $cli --help | Out-String)
  if($LASTEXITCODE -ne 0 -or $helpText -notmatch 'geodomdesk-cli exec' -or $helpText -notmatch '--admin-user' -or $helpText -notmatch '--prelogin-user'){throw 'Installed terminal CLI did not return the expected help'}
  if($helpText -cnotmatch '(?m)^Bundled CLI:\r?$'){throw 'Installed terminal CLI is not the bundled launcher'}
  $remoteConfigOption='allow-remote-config-modification'
  if((Read-Option $remoteConfigOption) -cne 'Y'){throw 'Remote configuration permission is not enabled by default'}
  $null=Invoke-Client -ClientArgs @('--option',$remoteConfigOption,'N')
  if((Read-Option $remoteConfigOption) -cne 'N'){throw 'A local user could not disable remote configuration'}
  $null=Invoke-Client -ClientArgs @('--option',$remoteConfigOption,'Y')
  foreach($name in @('printer_driver_adapter.dll','drivers\RustDeskPrinterDriver\RustDeskPrinterDriver.inf')) {
    if(-not (Test-Path -LiteralPath (Join-Path $appRoot $name))){throw "Printer component missing from installed package: $name"}
  }
  if(-not (Get-Printer -Name 'GeodomDesk Printer' -ErrorAction SilentlyContinue) -or
      (Get-ItemPropertyValue -LiteralPath $installKey -Name PRINTER) -cne '1'){throw 'Initial installation ignored the requested printer'}
  $fixtureCreated=$false
  $fixturePortCreated=$false
  try {
    if(-not (Get-Printer -Name 'RustDesk Printer' -ErrorAction SilentlyContinue)) {
      if(-not (Get-PrinterPort -Name 'RustDesk Printer' -ErrorAction SilentlyContinue)){
        Add-PrinterPort -Name 'RustDesk Printer'
        $fixturePortCreated=$true
      }
      Add-Printer -Name 'RustDesk Printer' -DriverName 'RustDesk v4 Printer Driver' -PortName 'RustDesk Printer'
      $fixtureCreated=$true
    }
    $null=Invoke-Client -ClientArgs @('--uninstall-remote-printer')
    if(-not (Get-Printer -Name 'RustDesk Printer') -or -not (Get-PrinterDriver -Name 'RustDesk v4 Printer Driver')){throw 'Uninstalling the independent queue affected the existing printer'}
    $null=Invoke-Client -ClientArgs @('--install-remote-printer')
    if(-not (Get-Printer -Name 'GeodomDesk Printer') -or -not (Get-Printer -Name 'RustDesk Printer')){throw 'Printer coexistence failed'}
    Write-Output 'Native printer installation and shared-driver coexistence verified.'
  } finally {
    if($fixtureCreated){Remove-Printer -Name 'RustDesk Printer'}
    if($fixturePortCreated -and (Get-PrinterPort -Name 'RustDesk Printer' -ErrorAction SilentlyContinue)){
      # The spooler can remove the unused test port when it removes the queue.
      Remove-PrinterPort -Name 'RustDesk Printer' -ErrorAction Continue
    }
  }
  $defaultId=Read-HostId
  $currentId=Invoke-Client -ClientArgs @('--get-id')
  if($currentId -cne $defaultId){throw 'A fresh installation did not retain its assigned ID as the default'}
  if($baseline) {
    if($priorId -cne $defaultId -or $priorVersion -eq $expectedVersion){throw 'Cross-version installation did not preserve the device ID or change version'}
    Write-Output "Windows upgrade retained the device ID: $priorVersion to $expectedVersion."
  } else {
    Write-Output "Fresh Windows installation verified: $expectedVersion."
  }
  Write-Output 'The host service retained its automatically assigned default ID.'

  # A busy staging directory must fail before the running service is stopped.
  $stage=Join-Path $appRoot '.geodomdesk-update'
  $marker=Join-Path $appRoot 'installer-test-marker.txt'
  $original=(Get-FileHash -LiteralPath $installed).Hash
  $before=Get-CimInstance Win32_Service -Filter "Name='GeodomDesk'"
  if(-not $before.ProcessId){throw 'Cannot identify the running service'}
  $null=New-Item -ItemType Directory -Path $stage
  try {
    Invoke-Package -ExpectFailure
    Invoke-Package -Update -ExpectFailure
    $after=Get-CimInstance Win32_Service -Filter "Name='GeodomDesk'"
    if($after.State -ne 'Running' -or $after.ProcessId -ne $before.ProcessId -or
        (Get-FileHash -LiteralPath $installed).Hash -cne $original -or
        (Invoke-Client -ClientArgs @('--get-id')) -cne $defaultId){
      throw 'Failed staging changed the service, application or device ID'
    }
  } finally {
    # Non-recursive. An unexpected backup must remain available for inspection.
    [IO.Directory]::Delete($stage)
  }
  $null=New-Item -ItemType File -Path $marker -Value 'retain'
  try {
    $null=Invoke-Client -ClientArgs @('--option',$remoteConfigOption,'N')
    $hostOptions=Join-Path (Split-Path -Parent $hostConfig) 'GeodomDesk2.toml'
    $override='(?m)^\s*["\x27]?allow-remote-config-modification["\x27]?\s*=\s*["\x27]N["\x27]'
    if((Get-Content -LiteralPath $hostOptions -Raw) -notmatch $override){throw 'Service did not store the test setting'}

    # The updater copies root files before subdirectories. Lock a nested file
    # so rollback must undo the attempted repair of the missing CLI.
    $cliHash=(Get-FileHash -LiteralPath $cli).Hash
    $savedCli=Join-Path $appRoot 'installer-test-original-cli.bin'
    Move-Item -LiteralPath $cli -Destination $savedCli
    $lock=[IO.File]::OpenRead((Join-Path $appRoot 'drivers\RustDeskPrinterDriver\RustDeskPrinterDriver.inf'))
    try {Invoke-Package -ExpectFailure} finally {$lock.Dispose()}
    Wait-HostPipe
    $recovered=Get-CimInstance Win32_Service -Filter "Name='GeodomDesk'"
    if($recovered.State -ne 'Running' -or $recovered.ProcessId -eq $before.ProcessId -or
        (Get-FileHash -LiteralPath $installed).Hash -cne $original -or
        (Test-Path -LiteralPath $cli) -or (Get-FileHash -LiteralPath $savedCli).Hash -cne $cliHash -or
        (Read-HostId) -cne $defaultId -or (Test-Path -LiteralPath $stage)){
      throw 'A locked payload file did not restore the working installation'
    }
    $null=Invoke-Client -ClientArgs @('--uninstall-remote-printer')
    if(Get-Printer | Where-Object Name -eq 'GeodomDesk Printer'){throw 'Printer fixture was not removed'}
    Invoke-Package -Options @('printer=1','FIREWALLRULES=0')
    Wait-HostPipe
    $after=Get-CimInstance Win32_Service -Filter "Name='GeodomDesk'"
    if($after.State -ne 'Running' -or $after.ProcessId -eq $recovered.ProcessId -or
        (Get-FileHash -LiteralPath $cli).Hash -cne $cliHash -or (Read-HostId) -cne $defaultId -or
        (Get-Content -LiteralPath $hostOptions -Raw) -notmatch $override -or
        $after.StartMode -ne $before.StartMode -or $after.PathName -ne $before.PathName -or
        (Invoke-Client -ClientArgs @('--get-id')) -cne $defaultId -or
        (Read-Option $remoteConfigOption) -cne 'N' -or
        (Get-Content -LiteralPath $marker -Raw) -cne 'retain' -or
        [Diagnostics.FileVersionInfo]::GetVersionInfo($installed).ProductVersion -cne $expectedVersion -or
        (Test-Path -LiteralPath $stage)){throw 'Reinstallation did not preserve the installation or settings'}
    if(-not (Get-Printer -Name 'GeodomDesk Printer') -or
        (Get-ItemPropertyValue -LiteralPath $installKey -Name PRINTER) -cne '1' -or
        (Get-ItemPropertyValue -LiteralPath $installKey -Name FIREWALLRULES) -cne '0' -or
        (Get-NetFirewallRule -PolicyStore PersistentStore -ErrorAction Stop | Where-Object DisplayName -eq 'GeodomDesk Service')){
      throw 'Reinstallation ignored printer or firewall choices'
    }
    Remove-Item -LiteralPath $savedCli

    # Older EXE entries may lack the WindowsInstaller flag. An ordinary update
    # must still find the installed package and keep existing preferences.
    $key='HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\GeodomDesk'
    if((Get-ItemPropertyValue -LiteralPath $key -Name InstallLocation).TrimEnd('\') -ne $appRoot){
      throw 'Unexpected installation registration'
    }
    Remove-ItemProperty -LiteralPath $key -Name WindowsInstaller
    Invoke-Package -Update
    Wait-HostPipe
    $updated=Get-CimInstance Win32_Service -Filter "Name='GeodomDesk'"
    if($updated.State -ne 'Running' -or $updated.ProcessId -eq $after.ProcessId -or
        (Get-ItemPropertyValue -LiteralPath $key -Name WindowsInstaller) -ne 0 -or
        (Get-ItemPropertyValue -LiteralPath $installKey -Name FIREWALLRULES) -cne '0' -or
        (Get-FileHash -LiteralPath $cli).Hash -cne $cliHash -or
        (Invoke-Client -ClientArgs @('--get-id')) -cne $defaultId -or
        (Read-Option $remoteConfigOption) -cne 'N' -or
        -not (Get-Printer -Name 'GeodomDesk Printer') -or (Test-Path -LiteralPath $stage)){
      throw 'EXE update did not repair registration or preserve settings'
    }
    Write-Output 'EXE update verified: staging failure, service restart, legacy registration and retained preferences.'
    $null=Invoke-Client -ClientArgs @('--option',$remoteConfigOption,'Y')
    if((Read-Option $remoteConfigOption) -ne 'Y'){throw 'Local setting was not restored'}
    Stop-Service -Name 'GeodomDesk' -ErrorAction Stop
    Invoke-Package -Options @('FIREWALLRULES=1')
    $rules=@(Get-NetFirewallRule -DisplayName 'GeodomDesk Service' -ErrorAction Stop)
    if((Get-Service -Name 'GeodomDesk').Status -ne 'Stopped' -or
        (Get-ItemPropertyValue -LiteralPath $installKey -Name FIREWALLRULES) -cne '1' -or
        $rules.Count -ne 2 -or $rules.Direction -notcontains 'Inbound' -or $rules.Direction -notcontains 'Outbound' -or
        -not (Get-Printer -Name 'GeodomDesk Printer') -or (Test-Path -LiteralPath $stage)){
      throw 'Reinstallation changed a stopped service or lost a component'
    }
    Invoke-Package -Options @('printer=0')
    if((Get-ItemPropertyValue -LiteralPath $installKey -Name PRINTER) -cne '0' -or
        (Get-ItemPropertyValue -LiteralPath $installKey -Name FIREWALLRULES) -cne '1' -or
        (Get-Printer | Where-Object Name -eq 'GeodomDesk Printer')){
      throw 'Printer removal did not preserve the firewall setting'
    }
    Start-Service -Name 'GeodomDesk'
    Wait-HostPipe
    Write-Output 'Silent installation verified: failed staging, locked file rollback, missing file repair, retained ID and options, stopped service.'
  } finally {Remove-Item -LiteralPath $marker -Force -ErrorAction SilentlyContinue}

  $expected=@{
    'custom-rendezvous-server'=$config.server.host
    'key'=$config.server.key
    'websocket-port'=$config.server.websocket_port
    'api-server'=$config.server.api
    'relay-server'=$config.server.relay
    'allow-auto-update'='Y'
  }
  foreach($name in $expected.Keys) {
    if((Read-Option $name) -cne [string]($expected[$name])){throw "Fixed setting differs: $name"}
  }
  # Negative tests: command-line edits and the former wrapper's import must be ignored.
  foreach($name in @('custom-rendezvous-server','key','api-server','relay-server','websocket-port')) {
    $null=Invoke-Client -ClientArgs @('--option',$name,'blocked.invalid')
    if((Read-Option $name) -cne [string]($expected[$name])){throw "Fixed setting could be changed: $name"}
  }
  $injected=@{host='blocked.invalid';key='unused';api='https://blocked.invalid';relay='blocked.invalid'} | ConvertTo-Json -Compress
  $encoded=[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($injected)).Replace('+','-').Replace('/','_')
  $characters=$encoded.ToCharArray();[Array]::Reverse($characters)
  $null=Invoke-Client -ClientArgs @('--config',(-join $characters))
  foreach($name in @('custom-rendezvous-server','key','api-server','relay-server','websocket-port')) {
    if((Read-Option $name) -cne [string]($expected[$name])){throw "Imported setting overrode the compiled value: $name"}
  }
  Write-Output 'Native installation and fixed connection settings verified; external configuration ignored and no password provisioned.'
  & (Join-Path $PSScriptRoot 'test-windows-import.ps1') -Client $installed -BuildConfig $BuildConfig
  # Recheck after the repair, rollback and update scenarios.
  & $compareBundle -Staged $staged -Installed $appRoot
  $engine = Join-Path (Split-Path -Parent $installed) 'flutter_windows.dll'
  if ((Get-FileHash -LiteralPath $engine -Algorithm SHA256).Hash -ne $env:ENGINE_SHA256) {
    throw 'Installed Windows engine differs from the validated build'
  }
  # A fresh process must restore DirectComposition after both software paths.
  foreach ($renderer in 'software','fallback','default') {
    & (Join-Path $PSScriptRoot 'test-main-window-redraw.ps1') -Client $installed -Renderer $renderer
  }
} finally {
  Stop-Service -Name 'GeodomDesk' -ErrorAction SilentlyContinue
}
