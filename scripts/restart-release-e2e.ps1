$ErrorActionPreference = 'Stop'
$pids = @(31148,33316,3076)
foreach ($p in $pids) { Stop-Process -Id $p -Force -ErrorAction SilentlyContinue }
Start-Sleep -Seconds 2
$root = 'F:\truyen_ma\nightmare_studio'
$bin = Join-Path $root 'target\release\nightmare-studio.exe'
$wasm = Join-Path $root 'crates\studio-web\dist'
$log = Join-Path $root 'data\logs'
New-Item -ItemType Directory -Force -Path $log | Out-Null
$cmds = @(
  ('"' + $bin + '" serve --host 127.0.0.1 --port 8001'),
  ('"' + $bin + '" web --host 127.0.0.1 --port 3001 --dist "' + $wasm + '" --api-url http://127.0.0.1:8001'),
  ('"' + $bin + '" mcp --host 127.0.0.1 --port 8200')
)
$names = @('rust-api-8001', 'rust-web-3001', 'rust-mcp-8200')
for ($i = 0; $i -lt $cmds.Count; $i++) {
  $out = Join-Path $log ($names[$i] + '.out.log')
  $err = Join-Path $log ($names[$i] + '.err.log')
  $command = 'cmd /c "cd /d "' + $root + '" && ' + $cmds[$i] + ' 1>"' + $out + '" 2>"' + $err + '"'
  $res = ([WMIClass]'Win32_Process').Create($command)
  Write-Output ($names[$i] + ' rc=' + $res.ReturnValue + ' pid=' + $res.ProcessId)
}
Start-Sleep -Seconds 5
Get-NetTCPConnection -State Listen -LocalPort 8001,3001,8200 | Select-Object LocalPort,OwningProcess
