#requires -Version 5.1
param([string]$Script = "$PSScriptRoot\..\..\skills\geodomdesk-cli\scripts\windows\Test-GeodomDeskRoute.ps1")
$ErrorActionPreference='Stop'
$folder = Join-Path ([IO.Path]::GetTempPath()) ('gd-route-tests-' + [Guid]::NewGuid().ToString('N'))
$files = @()
$count = 0
function Confirm-RouteTest($Condition, $Title) {
    if (-not $Condition) { throw "Failed: $Title" }
    $script:count++
}
function Save-Example([string]$Name,[int]$Offset=0,[string]$Service='Stopped') {
    $p=Join-Path $folder ([Guid]::NewGuid().ToString('N')+'.json')
    $item=@{schema='geodomdesk.local.v1'; node=$Name; utc=[DateTimeOffset]::UtcNow.ToUnixTimeSeconds()+$Offset
        services=@{GeodomDesk='Running';RustDesk='NotInstalled';sshd=$Service;WinRM='Stopped'}}
    [IO.File]::WriteAllText($p,($item|ConvertTo-Json -Compress))
    $script:files+=$p
    return $p
}
function Confirm-RouteError([string[]]$Nodes,[string[]]$Paths,[string]$Reason) {
    $out=& $Script -Route $Nodes -Reports $Paths | ConvertFrom-Json
    Confirm-RouteTest ($LASTEXITCODE -eq 1 -and $out.code -ceq $Reason -and $out.path_verified -eq $false) $Reason
}
try {
    [void][IO.Directory]::CreateDirectory($folder)
    $a=Save-Example 'node-A'
    $b=Save-Example 'node-B'
    $c=Save-Example 'node-C' 0 Running
    $nodes=@('node-A','node-B','node-C')
    $all=& $Script -Route $nodes -Reports $c,$b,$a | ConvertFrom-Json
    Confirm-RouteTest ($all.reports_complete -and -not $all.path_verified) 'local facts are not proof of transport'
    Confirm-RouteTest ($all.entry -eq 'node-A' -and $all.target -eq 'node-C') 'target'
    Confirm-RouteTest (($all.nodes.role -join ',') -eq 'entry,gateway,target') 'roles'
    Confirm-RouteTest ($all.nodes[2].next_step -eq 'verify_service_identity_and_login') 'login'
    $missing=& $Script -Route $nodes -Reports $c,$a | ConvertFrom-Json
    Confirm-RouteTest (-not $missing.reports_complete -and $missing.nodes[1].next_step -eq 'missing_report') 'middle missing'
    $two=& $Script -Route 'node-A','node-B' -Reports $a,$b | ConvertFrom-Json
    Confirm-RouteTest ($two.nodes[1].next_step -eq 'confirm_approved_endpoint') 'no service'
    Confirm-RouteError @('node-A','node-B','NODE-a') @($a,$b) 'route_loop'
    Confirm-RouteError @('node-A') @($a) 'invalid_route_length'
    Confirm-RouteError @('node-A','node-B') @($a,$c) 'unexpected_node'
    Confirm-RouteError $nodes @($a,$b,$a) 'duplicate_report'
    Confirm-RouteError @('node-A','../node') @($a) 'invalid_node_name'
    Confirm-RouteError $nodes @($a,(Save-Example 'node-B' -930)) 'refresh_report'
    Confirm-RouteError $nodes @($a,(Save-Example 'node-B' 120)) 'refresh_report'
    Confirm-RouteError $nodes @($a,(Save-Example 'node-B' 0 'Bogus')) 'invalid_service_state'
    $fault=& $Script -DeviceId '123;456' -ExpectedName 'node-A' | ConvertFrom-Json
    Confirm-RouteTest ($fault.code -eq 'invalid_device') 'reject bad input before calling CLI'
    $out=& $Script | ConvertFrom-Json
    Confirm-RouteTest ($out.node -eq [Environment]::MachineName -and $out.services.PSObject.Properties.Name.Count -eq 4) 'local'
    $safe=($out.PSObject.Properties.Name | Sort-Object) -join ','
    Confirm-RouteTest ($safe -ceq 'node,schema,services,utc') 'limited local data'
    "passed=$count runtime=$($PSVersionTable.PSVersion)"
} finally {
    foreach ($f in $files) {
        if ([IO.Path]::GetDirectoryName($f) -eq $folder) { Remove-Item -LiteralPath $f -Force }
    }
    [IO.Directory]::Delete($folder, $false)
}
