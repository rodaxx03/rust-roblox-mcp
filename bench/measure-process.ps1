param([int]$ProcId, [int]$Seconds = 10)
# CPU % (of one core), working set, private bytes and GPU % of one process over $Seconds.
$p = Get-Process -Id $ProcId
$cpu0 = $p.TotalProcessorTime.TotalMilliseconds
$gpuSamples = @()
$end = (Get-Date).AddSeconds($Seconds)
while ((Get-Date) -lt $end) {
  try {
    $c = Get-Counter "\GPU Engine(pid_$($ProcId)_*)\Utilization Percentage" -ErrorAction Stop
    $gpuSamples += ($c.CounterSamples | Measure-Object CookedValue -Sum).Sum
  } catch { $gpuSamples += 0 }
}
$p.Refresh()
$cpu1 = $p.TotalProcessorTime.TotalMilliseconds
$cpuPct = [math]::Round(($cpu1 - $cpu0) / ($Seconds * 1000) * 100, 1)
$gpu = if ($gpuSamples.Count) { [math]::Round(($gpuSamples | Measure-Object -Average).Average, 1) } else { 0 }
"cpu={0}% ws={1}MB private={2}MB gpu={3}% threads={4}" -f $cpuPct, [math]::Round($p.WorkingSet64/1MB), [math]::Round($p.PrivateMemorySize64/1MB), $gpu, $p.Threads.Count
