# Keeps Windows awake (no sleep, screen may still turn off) until you stop it.
# Start:  powershell -ExecutionPolicy Bypass -File scripts\keep-awake.ps1
# Stop:   Ctrl+C, or create a file named keep-awake.stop next to this script.

Add-Type -Namespace Win32 -Name Power -MemberDefinition @'
[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint esFlags);
'@

$ES_CONTINUOUS      = [uint32]2147483648
$ES_SYSTEM_REQUIRED = [uint32]1
$stopFile = Join-Path $PSScriptRoot "keep-awake.stop"
Remove-Item $stopFile -ErrorAction SilentlyContinue

Write-Host "Keeping the system awake. Stop with Ctrl+C or by creating $stopFile"
try {
    while (-not (Test-Path $stopFile)) {
        [void][Win32.Power]::SetThreadExecutionState($ES_CONTINUOUS -bor $ES_SYSTEM_REQUIRED)
        Start-Sleep -Seconds 30
    }
} finally {
    [void][Win32.Power]::SetThreadExecutionState($ES_CONTINUOUS)
    Write-Host "Stopped; normal sleep rules restored."
}
