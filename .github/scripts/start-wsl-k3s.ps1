param(
    [int]$Seconds = 240,
    [int]$Attempts = 2,
    [string]$Distro = 'l8s'
)

$ErrorActionPreference = 'Stop'
$clock = [Diagnostics.Stopwatch]::StartNew()
trap { Write-Output "::error title=K3s in WSL2 didn't start::$($_.InvocationInfo.Line.Trim()): $($_.Exception.Message)"; exit 1 }
$dir = Join-Path $env:RUNNER_TEMP 'wsl'
New-Item -ItemType Directory -Force $dir | Out-Null

# Lemonade's pod asks for 10,273 MiB with the engine the download tests add, which waits until the node fits it,
# beside K3s and the release's other pods. WSL reads this as its VM starts.
Set-Content -Encoding ascii (Join-Path $env:USERPROFILE '.wslconfig') @('[wsl2]', 'memory=12GB')

$rootfs = Join-Path $dir 'rootfs.tar.gz'
# Invoke-WebRequest retries only an HTTP error status, not a connection that fails or stalls, which curl retries.
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o $rootfs $env:UBUNTU_WSL_URL
if ($LASTEXITCODE -ne 0) { throw "curl exited $LASTEXITCODE for $env:UBUNTU_WSL_URL" }
$hash = (Get-FileHash -Algorithm SHA256 $rootfs).Hash
if ($hash -ne $env:UBUNTU_WSL_SHA256) { throw "$env:UBUNTU_WSL_URL is $hash, not $env:UBUNTU_WSL_SHA256" }
wsl.exe --import $Distro (Join-Path $dir $Distro) $rootfs --version 2
if ($LASTEXITCODE -ne 0) { throw "wsl --import exited $LASTEXITCODE" }
# Windows reaches the API server at the VM's own address, not through WSL's localhost relay, which reset the
# tests' connections to it under load.
$address = ("$(wsl.exe -d $Distro -u root -e hostname -I)".Trim() -split '\s+')[0]
if ($LASTEXITCODE -ne 0 -or $address -notmatch '^\d+\.\d+\.\d+\.\d+$') { throw "the distro's address isn't an IPv4 address: '$address'" }

# K3s's install script, at the version and hash l8s install uses, puts the binary in place. It starts no service,
# since the distro runs no systemd; the server below runs under a wsl.exe of its own.
$install = (Get-Content -Raw crates/cli/src/cmd/install.rs) -replace '\s+', ' '
$k3sVersion = [regex]::Match($install, 'const K3S_VERSION: &str = "([^"]+)"').Groups[1].Value
$scriptSha256 = [regex]::Match($install, 'const K3S_INSTALL_SH_SHA256: &str = "([^"]+)"').Groups[1].Value
$networks = [regex]::Match($install, 'const K3S_NETWORKS: &str = "([^"]+)"').Groups[1].Value
if (-not $k3sVersion -or -not $scriptSha256 -or -not $networks) { throw "crates/cli/src/cmd/install.rs no longer names K3S_VERSION, K3S_INSTALL_SH_SHA256, and K3S_NETWORKS" }
$script = Join-Path $dir 'k3s-install.sh'
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o $script "https://raw.githubusercontent.com/k3s-io/k3s/$k3sVersion/install.sh"
if ($LASTEXITCODE -ne 0) { throw "curl exited $LASTEXITCODE for K3s's install.sh at $k3sVersion" }
$hash = (Get-FileHash -Algorithm SHA256 $script).Hash
if ($hash -ne $scriptSha256) { throw "K3s's install.sh at $k3sVersion is $hash, not $scriptSha256" }
$server = Join-Path $dir 'k3s-server.sh'
# WSL mounts / private, and kubelet needs shared propagation for its volume mounts.
[IO.File]::WriteAllText($server, "mount --make-rshared /`nexec k3s server --disable=traefik $networks --tls-san $address --write-kubeconfig-mode=0644 >>/var/log/k3s.log 2>&1`n")
$wslDir = wsl.exe -d $Distro -u root -e wslpath -a $dir
if ($LASTEXITCODE -ne 0) { throw "wslpath exited $LASTEXITCODE" }
$curlHome = wsl.exe -d $Distro -u root -e wslpath -a (Resolve-Path .github/curl).Path
if ($LASTEXITCODE -ne 0) { throw "wslpath exited $LASTEXITCODE" }
wsl.exe -d $Distro -u root -e env "INSTALL_K3S_VERSION=$k3sVersion" "CURL_HOME=$curlHome" INSTALL_K3S_SKIP_ENABLE=true INSTALL_K3S_SKIP_START=true sh "$wslDir/k3s-install.sh"
if ($LASTEXITCODE -ne 0) { throw "K3s's install.sh exited $LASTEXITCODE" }

for ($attempt = 1; $attempt -le $Attempts; $attempt++) {
    Start-Process -FilePath wsl.exe -ArgumentList '-d', $Distro, '-u', 'root', '-e', 'sh', "$wslDir/k3s-server.sh" -WindowStyle Hidden
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    $ready = $false
    while (-not $ready -and [DateTime]::UtcNow -lt $deadline) {
        wsl.exe -d $Distro -u root -e k3s kubectl wait --for=condition=Ready node --all --timeout=10s --request-timeout=10s 2>$null
        $ready = $LASTEXITCODE -eq 0
        if (-not $ready) { Start-Sleep -Seconds 3 }
    }
    if ($ready) { break }
    Write-Output "::group::K3s's log, attempt $attempt"
    wsl.exe -d $Distro -u root -e tail -n 100 /var/log/k3s.log
    Write-Output '::endgroup::'
    if ($attempt -eq $Attempts) { throw "the node wasn't Ready within $Seconds s, on each of $Attempts attempts" }
    Write-Output "::warning::K3s's node wasn't Ready within $Seconds s; stopping the distro and trying again"
    wsl.exe --terminate $Distro
}

$kubeconfig = Join-Path $env:USERPROFILE '.kube\config'
New-Item -ItemType Directory -Force (Split-Path $kubeconfig) | Out-Null
$config = wsl.exe -d $Distro -u root -e cat /etc/rancher/k3s/k3s.yaml
if ($LASTEXITCODE -ne 0) { throw "reading K3s's kubeconfig exited $LASTEXITCODE" }
Set-Content -Encoding ascii $kubeconfig ($config -replace 'https://127\.0\.0\.1:6443', "https://$($address):6443")
$deadline = [DateTime]::UtcNow.AddSeconds(60)
do {
    kubectl get nodes -o wide --request-timeout=10s 2>$null
    $reached = $LASTEXITCODE -eq 0
    if (-not $reached) { Start-Sleep -Seconds 2 }
} while (-not $reached -and [DateTime]::UtcNow -lt $deadline)
if (-not $reached) { throw "kubectl on Windows didn't reach K3s at $($address):6443 within 60 s" }
"$env:RUNNER_TEMP\bin" | Out-File -Append -Encoding utf8 $env:GITHUB_PATH
Write-Output "::notice title=timing::K3s in WSL2 took $([int]$clock.Elapsed.TotalSeconds) s"
