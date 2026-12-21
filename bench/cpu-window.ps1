param([int]$ProcId, [int]$Seconds = 60)
# Average CPU % (of one core) and peak working set of a process over a window.
$p = Get-Process -Id $ProcId
$cpu0 = $p.TotalProcessorTime.TotalMilliseconds
$peak = 0; $sum = 0; $n = 0
$end = (Get-Date).AddSeconds($Seconds)
while ((Get-Date) -lt $end) {
  Start-Sleep -Milliseconds 500
  $p.Refresh(); $ws = $p.WorkingSet64 / 1MB
  $sum += $ws; $n++
  if ($ws -gt $peak) { $peak = $ws }
}
$p.Refresh()
"cpu_avg={0}% ws_avg={1}MB ws_peak={2}MB private={3}MB" -f [math]::Round(($p.TotalProcessorTime.TotalMilliseconds - $cpu0) / ($Seconds * 1000) * 100, 1), [math]::Round($sum / $n), [math]::Round($peak), [math]::Round($p.PrivateMemorySize64 / 1MB)
