#requires -Version 5.1
[CmdletBinding(DefaultParameterSetName='Local')]
param(
    [Parameter(ParameterSetName='Local')][switch]$Panel,
    [Parameter(Mandatory,ParameterSetName='Path')][string[]]$Route,
    [Parameter(Mandatory,ParameterSetName='Path')][string[]]$Reports,
    [Parameter(Mandatory,ParameterSetName='Device')][string]$DeviceId,
    [Parameter(Mandatory,ParameterSetName='Device')][string]$ExpectedName,
    [Parameter(ParameterSetName='Device')][ValidateSet('OpenSSH','WinRM-HTTPS')][string]$Service,
    [Parameter(ParameterSetName='Device')][string]$CliPath
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$mode = $PSCmdlet.ParameterSetName

function Test-NodeLabel([string]$Name) {
    return $Name -cmatch '\A[\p{L}0-9_][\p{L}0-9_\-]{0,62}\z'
}

function Get-LocalObservation {
    # Only local service states. A running service does not establish forwarding permission.
    $observed = [ordered]@{}
    foreach ($name in 'GeodomDesk','RustDesk','sshd','WinRM') {
        try {
            $observed[$name] = (Get-Service -Name $name -ErrorAction Stop).Status.ToString()
        } catch {
            $observed[$name] = if ($_.FullyQualifiedErrorId -like 'NoServiceFoundForGivenName*') {
                'NotInstalled'
            } else { 'Unknown' }
        }
    }
    return [ordered]@{
        schema = 'geodomdesk.local.v1'
        node = [Environment]::MachineName
        utc = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        services = $observed
    }
}

function Read-NodeObservation([string]$Path) {
    if (-not [IO.Path]::IsPathRooted($Path)) { $Path = Join-Path (Get-Location).Path $Path }
    if ($Path -notmatch '^[a-z]:[\\/]' -or $Path.Substring(2).Contains(':')) { throw 'local_file_required' }
    $file = Get-Item -LiteralPath $Path -Force
    if ($file.PSIsContainer -or $file.Extension -ne '.json' -or $file.Length -gt 8192 -or
        ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'invalid_report_file' }
    $item = [IO.File]::ReadAllText($file.FullName) | ConvertFrom-Json
    if ($item -is [array] -or $item.schema -cne 'geodomdesk.local.v1' -or
        $item.node -isnot [string] -or -not (Test-NodeLabel $item.node) -or
        $item.utc -isnot [long] -and $item.utc -isnot [int]) { throw 'invalid_report' }
    $age = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - $item.utc
    if ($age -gt 900 -or $age -lt -60) { throw 'refresh_report' }
    foreach ($key in 'GeodomDesk','RustDesk','sshd','WinRM') {
        if ($item.services.$key -isnot [string] -or
            $item.services.$key -notin 'Running','Stopped','NotInstalled','Unknown','Paused','StartPending','StopPending','ContinuePending','PausePending') {
            throw 'invalid_service_state'
        }
    }
    return $item
}

function Compare-RouteReports {
    if ($Route.Count -lt 2 -or $Route.Count -gt 16) { throw 'invalid_route_length' }
    if ($Reports.Count -gt 16) { throw 'too_many_reports' }
    $planned = @{}
    foreach ($node in $Route) {
        if (-not (Test-NodeLabel $node)) { throw 'invalid_node_name' }
        if ($planned.ContainsKey($node)) { throw 'route_loop' }
        $planned[$node] = $true
    }
    $byName = @{}
    foreach ($path in $Reports) {
        $record = Read-NodeObservation $path
        if (-not $planned.ContainsKey($record.node)) { throw 'unexpected_node' }
        if ($byName.ContainsKey($record.node)) { throw 'duplicate_report' }
        $byName[$record.node] = $record
    }
    $nodes = for ($i = 0; $i -lt $Route.Count; $i++) {
        $node = $Route[$i]
        $entry = $byName[$node]
        $last = $i -eq $Route.Count - 1
        $role = if ($last) { 'target' } elseif ($i -eq 0) { 'entry' } else { 'gateway' }
        $next = if (-not $entry) { 'missing_report' }
        elseif ($last) {
            if ('Running' -in $entry.services.sshd,$entry.services.WinRM) { 'verify_service_identity_and_login' }
            else { 'confirm_approved_endpoint' }
        } elseif ($i -eq 0) {
            if ('Running' -in $entry.services.GeodomDesk,$entry.services.RustDesk) { 'check_forwarding_permission' }
            else { 'verify_entry_client' }
        } else { 'verify_managed_gateway' }
        [ordered]@{ hop = $i+1; node = $node; role = $role; next_step = $next }
    }
    return [ordered]@{
        event = 'route_review'; entry = $Route[0]; target = $Route[-1]
        reports_complete = $byName.Count -eq $Route.Count
        nodes = @($nodes); path_verified = $false
    }
}

function Invoke-LocalCli([string[]]$Arguments) {
    $lines = & $script:exe @Arguments 2>$null
    $code = $LASTEXITCODE
    try { $payload = ($lines -join [Environment]::NewLine) | ConvertFrom-Json }
    catch { throw 'invalid_cli_json' }
    if ($payload -is [array] -or $code -ne 0 -or $payload.ok -isnot [bool] -or -not $payload.ok) {
        if ($payload.phase -in 'connect','account_auth','authentication','target','security','capability','forward_target','recent','presence') {
            throw ('cli_' + $payload.phase)
        }
        throw 'cli_failed'
    }
    return $payload
}

function Get-OwnedIds([string]$Id) {
    $list = Invoke-LocalCli @('tunnel','list','--id',$Id,'--json')
    if ($list.event -ne 'tunnel_list' -or $list.tunnels -isnot [array]) { throw 'invalid_tunnel_list' }
    foreach ($record in $list.tunnels) {
        if (-not $record.tunnel_id) { throw 'invalid_tunnel_list' }
        [string]$record.tunnel_id
    }
}

function Test-ApprovedDevice {
    $id = $DeviceId -replace '\s',''
    if ($id -notmatch '^[0-9]{6,16}$' -or -not (Test-NodeLabel $ExpectedName)) { throw 'invalid_device' }
    if (-not $CliPath) { $CliPath = Join-Path $env:ProgramFiles 'GeodomDesk\geodomdesk-cli.exe' }
    if ($CliPath -notmatch '^[a-z]:[\\/]' -or [IO.Path]::GetFileName($CliPath) -ne 'geodomdesk-cli.exe') {
        throw 'explicit_local_cli_required'
    }
    $script:exe = (Get-Item -LiteralPath $CliPath).FullName
    $help = (& $script:exe --help) -join ' '
    foreach ($option in 'device list','--query','--online','--non-interactive') {
        if (-not $help.Contains($option)) { throw 'cli_capability_missing' }
    }
    $recent = Invoke-LocalCli @('device','list','--recent','--online','--query',$id,'--json','--non-interactive')
    if ($recent.event -ne 'device_list' -or $recent.devices -isnot [array]) { throw 'invalid_device_list' }
    $matchesById = @($recent.devices | Where-Object { $_.id -eq $id })
    if (-not $matchesById.Count) { throw 'not_confirmed_online' }
    if ($matchesById.Count -ne 1 -or $matchesById[0].hostname -ne $ExpectedName -or
        $matchesById[0].platform -ne 'Windows' -or $matchesById[0].online -ne $true) { throw 'device_mismatch' }
    $result = [ordered]@{
        event = 'entry_check'; node = $ExpectedName; online = $true; tcp = 'not_checked'
        application_verified = $false; path_verified = $false
    }
    if (-not $Service) { return $result }
    foreach ($option in 'doctor','tunnel list','--remote-port','--expect-hostname','--expect-platform','--connect-timeout') {
        if (-not $help.Contains($option)) { throw 'cli_capability_missing' }
    }
    $port = if ($Service -eq 'OpenSSH') { '22' } else { '5986' }
    $before = @(Get-OwnedIds $id)
    try {
        $diag = Invoke-LocalCli @('doctor','--id',$id,'--expect-hostname',$ExpectedName,'--expect-platform','Windows',
            '--remote-host','127.0.0.1','--remote-port',$port,'--non-interactive','--connect-timeout','20','--json')
        if ($diag.event -ne 'diagnostic' -or $diag.command_transport -ne 'tcp' -or
            $diag.hostname -ne $ExpectedName -or $diag.platform -ne 'Windows' -or
            $diag.remote_host -ne '127.0.0.1' -or $diag.remote_port -ne [int]$port -or
            $diag.encrypted -ne $true) { throw 'unverified_transport' }
        $result.tcp = 'connected'
        $result.service = $Service
        $result.connect_ms = $diag.connect_ms
    } finally {
        $after = @(Get-OwnedIds $id)
        if (@($after | Where-Object { $_ -notin $before }).Count) { throw 'check_changed_tunnel_list' }
    }
    $result.new_tunnels = 0
    return $result
}

try {
    if ($mode -eq 'Path') { $summary = Compare-RouteReports }
    elseif ($mode -eq 'Device') { $summary = Test-ApprovedDevice }
    else { $summary = Get-LocalObservation }
    $json = $summary | ConvertTo-Json -Depth 5 -Compress
    if ($Panel) {
        Write-Host ('本机检查    ' + $summary.node) -ForegroundColor Cyan
        Write-Host '仅检查本机服务状态。不会启动服务、打开端口或发送数据。'
        foreach ($key in $summary.services.Keys) { Write-Host ('{0,-15} {1}' -f $key,$summary.services[$key]) }
        Write-Host '服务在运行仍需核对授权。窗口关闭后没有后台进程。'
        $outFile = Join-Path $PSScriptRoot ('GeodomDesk-{0}-{1}.json' -f $summary.node,$summary.utc)
        $file = [IO.File]::Open($outFile,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
        try {
            $data = [Text.Encoding]::UTF8.GetBytes($json)
            $file.Write($data,0,$data.Length)
        } finally { $file.Dispose() }
        Write-Host ('报告（15 分钟内使用）   ' + $outFile)
    } else { $json }
} catch {
    $reason = $_.Exception.Message
    if ($reason -cnotmatch '\A[a-z_]{3,60}\z') { $reason = 'check_failed' }
    if ($Panel) { Write-Host ('检查中止    ' + $reason) -ForegroundColor Yellow }
    else { [ordered]@{ event='check_failed'; code=$reason; path_verified=$false } | ConvertTo-Json -Compress }
    exit 1
}
