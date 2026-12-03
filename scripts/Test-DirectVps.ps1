param(
    [System.Net.IPAddress]$Gateway,
    [System.Net.IPAddress]$DnsServer,
    [System.Net.IPAddress]$ServerAddress,
    [int]$InterfaceIndex,
    [string]$NetworkProfile = (Join-Path $PSScriptRoot '../.local/private/network-test.json'),
    [string]$DnsProbeName,
    [ValidateSet('all','remote-loopback','h3-repeat')][string]$TestScope = 'all',
    [switch]$Run
)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$profile = if (Test-Path -LiteralPath $NetworkProfile) {
    Get-Content -LiteralPath $NetworkProfile -Raw | ConvertFrom-Json
} else { $null }
if (!$Gateway -and $profile.gateway) { $Gateway = [System.Net.IPAddress]$profile.gateway }
if (!$DnsServer -and $profile.dns_server) { $DnsServer = [System.Net.IPAddress]$profile.dns_server }
if (!$ServerAddress -and $env:PASSGO_TEST_HOST) { $ServerAddress = [System.Net.IPAddress]$env:PASSGO_TEST_HOST }
if (!$InterfaceIndex -and $profile.source_address) {
    $interfaces = @(Get-NetIPAddress -AddressFamily IPv4 -IPAddress $profile.source_address -ErrorAction SilentlyContinue |
        Where-Object AddressState -eq Preferred)
    if ($interfaces.Count -ne 1) { throw 'The saved source address is absent or ambiguous; select InterfaceIndex explicitly.' }
    $InterfaceIndex = $interfaces[0].InterfaceIndex
}
if (!$Gateway -or !$DnsServer -or !$ServerAddress -or !$InterfaceIndex) {
    throw 'Supply Gateway, DnsServer, a numeric ServerAddress and InterfaceIndex, or use the private network-test.json and PASSGO_TEST_HOST.'
}
$env:TEMP = Join-Path $project '.local/tmp'
$env:TMP = $env:TEMP
$env:PYTHONDONTWRITEBYTECODE = '1'
$env:PYTHONIOENCODING = 'utf-8'
if ($Gateway.AddressFamily -ne 'InterNetwork' -or $DnsServer.AddressFamily -ne 'InterNetwork' -or $ServerAddress.AddressFamily -ne 'InterNetwork') {
    throw 'This test accepts explicit IPv4 gateway, DNS and VPS addresses only.'
}
$prefix = "$ServerAddress/32"
$addresses = @(Get-NetIPAddress -InterfaceIndex $InterfaceIndex -AddressFamily IPv4 |
    Where-Object AddressState -eq Preferred)
$address = if ($profile.source_address) {
    $addresses | Where-Object IPAddress -eq $profile.source_address | Select-Object -First 1
} else { $addresses | Select-Object -First 1 }
if (!$address) { throw 'No usable address on the selected interface.' }
if ($profile.prefix_length -and $address.PrefixLength -ne $profile.prefix_length) {
    throw 'The saved subnet prefix no longer matches the interface; review the private test profile.'
}
$localBytes = ([System.Net.IPAddress]$address.IPAddress).GetAddressBytes()
$gatewayBytes = $Gateway.GetAddressBytes()
for ($bit = 0; $bit -lt $address.PrefixLength; $bit++) {
    $byte = [int][Math]::Floor($bit / 8)
    $mask = 1 -shl (7 - ($bit % 8))
    if (($localBytes[$byte] -band $mask) -ne ($gatewayBytes[$byte] -band $mask)) {
        throw 'The gateway must be on the selected interface subnet.'
    }
}
$existing = @(Get-NetRoute -DestinationPrefix $prefix -PolicyStore ActiveStore -ErrorAction SilentlyContinue)
if ($existing | Where-Object { $_.NextHop -ne "$Gateway" -or $_.InterfaceIndex -ne $InterfaceIndex }) {
    throw 'A conflicting VPS-specific route exists; it will not be overwritten.'
}
$defaultBefore = @(Get-NetRoute -DestinationPrefix '0.0.0.0/0' -PolicyStore ActiveStore |
    Select-Object DestinationPrefix,InterfaceIndex,NextHop,RouteMetric | Sort-Object InterfaceIndex,NextHop) | ConvertTo-Json -Compress
$dnsBefore = @(Get-DnsClientServerAddress -InterfaceIndex $InterfaceIndex |
    Select-Object AddressFamily,ServerAddresses) | ConvertTo-Json -Compress -Depth 4
if ($profile.default_gateway -and !(Get-NetRoute -DestinationPrefix '0.0.0.0/0' -InterfaceIndex $InterfaceIndex |
    Where-Object NextHop -eq $profile.default_gateway)) { throw 'The original default gateway differs from the saved test profile.' }
$admin = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
[pscustomobject]@{ Source=$address.IPAddress; Prefix=$prefix; Gateway="$Gateway"; TestDns="$DnsServer"; Interface=$InterfaceIndex; ExistingRoute=($existing.Count -gt 0); Administrator=$admin; Run=$Run } | Format-List
if (!$Run) { return }
if (!$admin -and !$existing.Count) { throw 'Creating the temporary host route requires an administrator PowerShell session.' }
if ($env:PASSGO_TEST_HOST -ne "$ServerAddress") { throw 'PASSGO_TEST_HOST must equal the selected VPS address.' }
foreach ($name in @('PASSGO_TEST_PORT','PASSGO_TEST_USER','PASSGO_TEST_PASSWORD','PASSGO_TEST_HOSTKEY_SHA256')) {
    if (![Environment]::GetEnvironmentVariable($name)) { throw "Missing environment value: $name" }
}
$runDir = Join-Path $project ('.local/route-tests/' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $runDir,$env:TEMP | Out-Null
$created = $null
$oldTestDns = $env:PASSGO_TEST_DNS
Push-Location $project
try {
    # ActiveStore lasts only for this boot. Finally removes only this newly created route.
    if (!$existing.Count) {
        $created = New-NetRoute -DestinationPrefix $prefix -InterfaceIndex $InterfaceIndex -NextHop "$Gateway" -RouteMetric 1 -PolicyStore ActiveStore
    }
    $route = Find-NetRoute -RemoteIPAddress "$ServerAddress" | Where-Object DestinationPrefix
    if ($route.DestinationPrefix -ne $prefix -or $route.NextHop -ne "$Gateway" -or $route.InterfaceIndex -ne $InterfaceIndex) {
        throw 'The selected VPS route did not become effective.'
    }
    [pscustomobject]@{
        schema=2; source=$address.IPAddress; gateway="$Gateway"; dns_server="$DnsServer"; destination="$ServerAddress";
        interface=$InterfaceIndex; local_next_hop_verified=$true;
        reused_existing_route=($existing.Count -gt 0); dns_probe_performed=[bool]$DnsProbeName;
        gateway_upstream_path_verified=$false; timestamp=[DateTimeOffset]::Now.ToString('o')
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $runDir 'path.json') -Encoding utf8
    # Per-test resolver only. Numeric VPS connections do not consult system DNS.
    $env:PASSGO_TEST_DNS = "$DnsServer"
    if ($DnsProbeName) {
        Resolve-DnsName -Name $DnsProbeName -Server "$DnsServer" -DnsOnly -NoHostsFile -ErrorAction Stop |
            ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $runDir 'dns-probe.json') -Encoding utf8
    }
    & python (Join-Path $PSScriptRoot 'vps_test.py') --scope $TestScope 2>&1 | Tee-Object -FilePath (Join-Path $runDir 'test.log')
    $testExit = $LASTEXITCODE
    if ($testExit) { throw "VPS harness failed with exit code $testExit; inspect the private log." }
} finally {
    try {
        if ($created) { $created | Remove-NetRoute -Confirm:$false -ErrorAction Stop }
    } finally {
        $env:PASSGO_TEST_DNS = $oldTestDns
        Pop-Location
    }
    $defaultAfter = @(Get-NetRoute -DestinationPrefix '0.0.0.0/0' -PolicyStore ActiveStore |
        Select-Object DestinationPrefix,InterfaceIndex,NextHop,RouteMetric | Sort-Object InterfaceIndex,NextHop) | ConvertTo-Json -Compress
    $dnsAfter = @(Get-DnsClientServerAddress -InterfaceIndex $InterfaceIndex |
        Select-Object AddressFamily,ServerAddresses) | ConvertTo-Json -Compress -Depth 4
    if ($defaultAfter -ne $defaultBefore -or $dnsAfter -ne $dnsBefore) {
        throw 'Default routes or system DNS changed during the test; review the private evidence. No unrelated setting was overwritten.'
    }
}
Write-Output "Test complete; owned route removed, pre-existing route preserved. Evidence: $runDir"
