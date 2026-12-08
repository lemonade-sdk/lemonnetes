param(
    [int]$Seconds = 360,
    [int]$Attempts = 2,
    [string]$InstallDir = "$env:ProgramFiles\Rancher Desktop"
)

$ErrorActionPreference = 'Stop'
trap { Write-Output "::error title=Rancher Desktop start failed::$($_.InvocationInfo.Line.Trim()): $($_.Exception.Message)"; exit 1 }
$diagnostics = Join-Path $env:RUNNER_TEMP 'rd-diagnostics'

function Invoke-WithDeadline {
    param([string]$FilePath, [string[]]$ArgumentList, [int]$Seconds, [string]$Log)
    $process = Start-Process -FilePath $FilePath -ArgumentList $ArgumentList -NoNewWindow -PassThru `
        -RedirectStandardOutput $Log -RedirectStandardError "$Log.stderr"
    if ($process.WaitForExit($Seconds * 1000)) {
        return $process.ExitCode
    }
    try {
        $process.Kill()
    } catch {
        Write-Host "Couldn't stop $($FilePath): $_"
    }
    return $null
}

New-Item -ItemType Directory -Force $diagnostics | Out-Null
try {
    $exit = Invoke-WithDeadline wsl @('--shutdown') 60 (Join-Path $diagnostics 'wsl_shutdown_before_start.txt')
    Write-Output "wsl --shutdown: $(if ($null -eq $exit) { 'timed out after 60 s' } else { "exit $exit" })"
} catch {
    Write-Output "wsl --shutdown: $_"
}

for ($attempt = 1; $attempt -le $Attempts; $attempt++) {
    $dir = Join-Path $diagnostics "attempt-$attempt"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    $rdctl = Join-Path $dir 'rdctl.log'
    # rdctl hands its output handles to Rancher Desktop, which keeps them for the job, so they go to files.
    $exit = Invoke-WithDeadline rdctl @(
        'start', '--no-modal-dialogs', '--application.updater.enabled=false', '--application.telemetry.enabled=false',
        '--kubernetes.enabled', '--kubernetes.version=1.37.1', '--container-engine.name=containerd',
        '--wait', "--wait-timeout=$($Seconds - 30)s"
    ) $Seconds $rdctl
    Get-Content $rdctl, "$rdctl.stderr" -Tail 50 -ErrorAction SilentlyContinue | ForEach-Object { $_.Substring(0, [Math]::Min($_.Length, 500)) }
    if ($null -eq $exit) {
        $reason = "rdctl start didn't return within $Seconds s"
    } elseif ($exit -ne 0) {
        $reason = "rdctl start exited with $exit"
    } else {
        $reason = "the node wasn't Ready within $Seconds s"
        while ([DateTime]::UtcNow -lt $deadline) {
            $ready = Invoke-WithDeadline kubectl @('wait', '--for=condition=Ready', 'node', '--all', '--timeout=10s') 20 (Join-Path $dir 'kubectl.log')
            if ($ready -eq 0) {
                Get-Content (Join-Path $dir 'kubectl.log')
                $free = Join-Path $dir 'free.log'
                $exit = Invoke-WithDeadline rdctl @('shell', 'free', '-m') 30 $free
                Write-Output "The VM's memory, from rdctl shell free -m: $(if ($null -eq $exit) { 'timed out after 30 s' } else { "exit $exit" })"
                Get-Content $free, "$free.stderr" -ErrorAction SilentlyContinue
                exit 0
            }
            Start-Sleep -Seconds 5
        }
    }

    Write-Output "::group::Diagnostics for attempt $attempt, in $dir"
    foreach ($command in @(
            @('rdctl', 'api', '/v1/backend_state'),
            @('wsl', '--list', '--verbose'),
            @('wsl', '--status'),
            @('hcsdiag', 'list'),
            @('hnsdiag', 'list', 'networks'),
            @('kubectl', 'get', 'nodes', '-o', 'wide')
        )) {
        $log = Join-Path $dir "$($command -join '_' -replace '[^\w.-]', '').txt"
        try {
            $exit = Invoke-WithDeadline $command[0] $command[1..($command.Length - 1)] 15 $log
            Write-Output "$($command -join ' '): $(if ($null -eq $exit) { 'timed out after 15 s' } else { "exit $exit" })"
            Get-Content $log, "$log.stderr" -TotalCount 40 -ErrorAction SilentlyContinue
        } catch {
            Write-Output "$($command -join ' '): $_"
        }
    }
    $env:RD_DIAGNOSTICS_DIR = $dir
    $windows = {
        $dir = $env:RD_DIAGNOSTICS_DIR
        Get-Process | Sort-Object WorkingSet64 -Descending | Select-Object -First 30 Id, Name, CPU, WorkingSet64, Path |
            Format-Table -AutoSize | Out-String -Width 300 | Out-File (Join-Path $dir 'processes.txt')
        # The copy holds the runner's Docker credential until the workflow's next step redacts it and prints its end.
        if ($env:RD_LOGS_DIR -and (Test-Path $env:RD_LOGS_DIR)) {
            Copy-Item -Recurse $env:RD_LOGS_DIR (Join-Path $dir 'rd-logs')
        }
        Get-CimInstance Win32_OperatingSystem -OperationTimeoutSec 20 |
            Select-Object FreePhysicalMemory, TotalVisibleMemorySize, FreeVirtualMemory | Format-List | Out-String | Tee-Object (Join-Path $dir 'memory.txt')
        Get-WinEvent -LogName Microsoft-Windows-Hyper-V-Compute-Admin -MaxEvents 100 |
            Format-List TimeCreated, Id, LevelDisplayName, Message | Out-File (Join-Path $dir 'hyper-v-compute.txt')
    }
    $log = Join-Path $dir 'windows.txt'
    $exit = Invoke-WithDeadline ([Environment]::ProcessPath) @('-NoProfile', '-EncodedCommand', [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes("$windows"))) 60 $log
    Write-Output "Processes, Rancher Desktop's logs, memory, and Hyper-V's events: $(if ($null -eq $exit) { 'timed out after 60 s' } else { "exit $exit" })"
    Get-Content $log, "$log.stderr" -ErrorAction SilentlyContinue
    Write-Output '::endgroup::'

    if ($attempt -eq $Attempts) {
        Write-Output "::error::Rancher Desktop didn't start in $Attempts attempts, the last because $reason; its diagnostics are in the job's artifacts"
        exit 1
    }
    Write-Output "::warning::Rancher Desktop didn't start: $reason; stopping it and WSL, and trying again"
    'retried=true' | Out-File -Append -Encoding utf8 $env:GITHUB_OUTPUT
    Get-Process | Where-Object Path -Like (Join-Path $InstallDir '*') | Stop-Process -Force -ErrorAction SilentlyContinue
    try {
        $exit = Invoke-WithDeadline wsl @('--shutdown') 60 (Join-Path $dir 'wsl_shutdown.txt')
        Write-Output "wsl --shutdown: $(if ($null -eq $exit) { 'timed out after 60 s' } else { "exit $exit" })"
    } catch {
        Write-Output "wsl --shutdown: $_"
    }
}
