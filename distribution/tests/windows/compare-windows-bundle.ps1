param(
  [Parameter(Mandatory=$true)][string]$Staged,
  [Parameter(Mandatory=$true)][string]$Installed
)
$ErrorActionPreference = 'Stop'

# An earlier installation can leave a working CLI or renderer with the wrong build.
$files = @(
  'GeodomDesk.exe', 'geodomdesk-cli.exe', 'librustdesk.dll',
  'flutter_windows.dll', 'data/app.so',
  'texture_rgba_renderer_plugin.dll', 'flutter_gpu_texture_renderer_plugin.dll',
  'virtual_display/MttVDD.inf', 'virtual_display/MttVDD.dll',
  'virtual_display/MttVDD.cat', 'virtual_display/LICENSE.txt'
)
foreach ($name in $files) {
  $source = Get-Item -LiteralPath (Join-Path $Staged $name)
  $target = Get-Item -LiteralPath (Join-Path $Installed $name)
  if ($source.PSIsContainer -or $target.PSIsContainer -or !$source.Length -or
      $source.Length -ne $target.Length -or
      (Get-FileHash -LiteralPath $source.FullName -Algorithm SHA256).Hash -cne
      (Get-FileHash -LiteralPath $target.FullName -Algorithm SHA256).Hash) {
    throw "Installed file differs from the verified bundle: $name"
  }
}
Write-Output "Verified $($files.Count) installed client, CLI, renderer and virtual display files."
