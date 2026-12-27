$marker = '__MARKER__'
$ProgressPreference = 'SilentlyContinue'
$utf8 = New-Object System.Text.UTF8Encoding -ArgumentList $false
[Console]::InputEncoding = $utf8
[Console]::OutputEncoding = $utf8
$OutputEncoding = $utf8
$shell = if (__CORE__) {
    $installed = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'PowerShell\7\pwsh.exe'
    if (Test-Path -LiteralPath $installed -PathType Leaf) {
        $installed
    } else {
        Get-Command pwsh.exe -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1 -ExpandProperty Source
    }
} else {
    (Get-Process -Id $PID).Path
}
if (!$shell -or !(Test-Path -LiteralPath $shell -PathType Leaf)) {
    [Console]::WriteLine("`n${marker}:ERROR:Requested PowerShell is unavailable")
    exit 1
}
[Console]::WriteLine("`n${marker}:READY")
$payload = New-Object System.Text.StringBuilder
for ($i = 1; $i -le __LINES__; $i++) {
    $line = [Console]::ReadLine()
    if ($null -eq $line) { exit 1 }
    [void]$payload.Append($line)
    if ($i % __BATCH__ -eq 0) { [Console]::WriteLine("`n${marker}:ACK") }
}
$payload = $payload.ToString()
$sha = [Security.Cryptography.SHA256]::Create()
try {
    $digest = [BitConverter]::ToString($sha.ComputeHash($utf8.GetBytes($payload))).Replace('-', '')
} finally {
    $sha.Clear()
}
if ($digest -ne '__DIGEST__') {
    [Console]::WriteLine("`n${marker}:ERROR:Legacy terminal script checksum mismatch")
    exit 1
}
$parts = $payload.Split(':', 2)
$script = $utf8.GetString([Convert]::FromBase64String($parts[1]))
[Console]::WriteLine("`n${marker}:START")
$window = 0
$buf = [Collections.Generic.List[byte]]::new(168)
function Flush-GdChunk([byte[]]$chunk) {
    $record = [Convert]::ToBase64String($chunk)
    [Console]::WriteLine("`n${marker}:DATA:$record")
    $script:window++
    # Keep records and separators inside the old 24-row console viewport.
    if ($script:window % 8 -eq 0) {
        [Console]::WriteLine("`n${marker}:WINDOW`n")
        if ([Console]::ReadLine() -ne 'GDOUTPUT') { exit 1 }
    }
}
$bootstrap = "& ([ScriptBlock]::Create([Text.Encoding]::Unicode.GetString([Convert]::FromBase64String('$($parts[0])'))))"
$script | & $shell -NoLogo -NoProfile -NonInteractive -OutputFormat Text -Command $bootstrap 2>&1 | ForEach-Object {
    $bytes = $utf8.GetBytes($_.ToString() + "`n")
    $buf.AddRange($bytes)
    $off = 0
    while ($buf.Count - $off -ge 84) {
        $chunk = $buf.GetRange($off, 84).ToArray()
        $off += 84
        Flush-GdChunk $chunk
    }
    if ($off -gt 0) {
        $buf.RemoveRange(0, $off)
    }
}
if ($buf.Count -gt 0) {
    Flush-GdChunk ($buf.ToArray())
}
$code = if ($null -eq $LASTEXITCODE) { 0 } else { $LASTEXITCODE }
[Console]::WriteLine("`n${marker}:END:$code`n")
