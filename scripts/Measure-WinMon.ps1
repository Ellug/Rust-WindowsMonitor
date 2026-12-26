# Measure just the WinMon process. Working set includes shared pages.
param(
    [ValidateRange(2, 3600)][int]$Seconds = 60,
    [int]$MonitorId = 0
)
$ErrorActionPreference = 'Stop'
if (-not ('WinMonMetrics' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class WinMonMetrics {
    [DllImport("kernel32.dll")]
    public static extern bool QueryProcessCycleTime(IntPtr h, out ulong cycles);

    // PROCESS_MEMORY_COUNTERS_EX2 extends the older structure with private WS.
    [StructLayout(LayoutKind.Sequential)]
    private struct Counters {
        public uint Size, PageFaultCount;
        public UIntPtr PeakWorkingSet, WorkingSet, PeakPaged, Paged, PeakNonPaged,
            NonPaged, Pagefile, PeakPagefile, PrivateUsage, PrivateWorkingSet;
        public ulong SharedCommitUsage;
    }
    [DllImport("psapi.dll")]
    private static extern bool GetProcessMemoryInfo(IntPtr h, out Counters data, uint size);

    public static long PrivateResidentBytes(IntPtr h) {
        Counters data;
        uint size = (uint)Marshal.SizeOf(typeof(Counters));
        if (!GetProcessMemoryInfo(h, out data, size) || data.Size < size) return -1;
        return (long)data.PrivateWorkingSet.ToUInt64();
    }
}
'@
}

if ($MonitorId -eq 0) {
    $matchesByName = @(Get-Process -Name WinMon)
    if ($matchesByName.Count -ne 1) {
        throw 'Specify a single WinMon process with -MonitorId.'
    }
    $MonitorId = $matchesByName[0].Id
}

$process = Get-Process -Id $MonitorId
try {
    $handle = $process.Handle
    $startCycles = [uint64]0
    $endCycles = [uint64]0
    $privateSum = [int64]0
    $residentSum = [int64]0
    $residentAvailable = $true
    $workingSetSum = [int64]0
    $startCpu = $process.TotalProcessorTime.TotalMilliseconds
    if (![WinMonMetrics]::QueryProcessCycleTime($handle, [ref]$startCycles)) {
        throw 'Cannot query initial CPU cycles.'
    }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    for ($i = 1; $i -le $Seconds; $i++) {
        $wait = $i * 1000 - $clock.ElapsedMilliseconds
        if ($wait -gt 0) { Start-Sleep -Milliseconds $wait }
        $process.Refresh()
        if ($process.HasExited) { throw 'WinMon exited during measurement.' }
        $privateSum += $process.PrivateMemorySize64
        $workingSetSum += $process.WorkingSet64
        if ($residentAvailable) {
            $resident = [WinMonMetrics]::PrivateResidentBytes($handle)
            if ($resident -lt 0) { $residentAvailable = $false }
            else { $residentSum += $resident }
        }
    }
    $elapsed = $clock.ElapsedMilliseconds
    $cpu = $process.TotalProcessorTime.TotalMilliseconds - $startCpu
    if (![WinMonMetrics]::QueryProcessCycleTime($handle, [ref]$endCycles)) {
        throw 'Cannot query final CPU cycles.'
    }
    $residentMean = if ($residentAvailable) { [math]::Round($residentSum / $Seconds / 1KB) }
    [pscustomobject]@{
        Id                = $process.Id
        ElapsedMs         = $elapsed
        CpuMs             = $cpu
        TotalCycles       = $endCycles - $startCycles
        MeanPrivateKiB    = [math]::Round($privateSum / $Seconds / 1KB)
        MeanPrivateWorkingSetKiB = $residentMean
        MeanWorkingSetKiB = [math]::Round($workingSetSum / $Seconds / 1KB)
        Threads           = $process.Threads.Count
        Handles           = $process.HandleCount
        Image             = $process.Path
    }
} finally {
    $process.Dispose()
}
