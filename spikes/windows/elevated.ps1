# Spike S3, the parts that need an administrator (run once, elevated; every change is
# undone at the end):
#   C.9  a second local account tries the daemon socket (user-only ACL, and an
#        Everyone ACL as the control that proves the account could connect at all)
#   D    AppContainer: list access on C:\ only (PowerShell's start location) and
#        read access on C:\Program Files\nodejs (npm), revoked afterwards
# Usage (from an elevated PowerShell, or Start-Process -Verb RunAs):
#   elevated.ps1 -Exe <windows-spike.exe> -Container <AppContainer SID> -Out <dir>
param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $Container,
    [Parameter(Mandatory)] [string] $Out,
    [string] $UserOnlySock = "$env:USERPROFILE\.openchef-spike\c9-user-only.sock",
    [string] $OpenSock = "$env:USERPROFILE\.openchef-spike\c9-everyone.sock"
)
$ErrorActionPreference = 'Continue'
$log = Join-Path $Out 'elevated.log'
function Log($m) { "$(Get-Date -Format HH:mm:ss) $m" | Tee-Object -FilePath $log -Append }

# --- D: grants for the AppContainer -------------------------------------------------
Log (icacls 'C:\' /grant "*${Container}:(RX)" | Out-String)
Log (icacls 'C:\Program Files\nodejs' /grant "*${Container}:(OI)(CI)(RX)" /T /Q | Out-String)

# --- C.9: a second account ------------------------------------------------------------
$user = 'ocs3test'
$pw = -join ((48..57) + (65..90) + (97..122) | Get-Random -Count 20 | ForEach-Object { [char]$_ }) + '!a1'
$sec = ConvertTo-SecureString $pw -AsPlainText -Force
New-LocalUser -Name $user -Password $sec -AccountNeverExpires -Description 'OpenChef S3 spike, temporary' | Out-Null
Log "created local user $user"
$pub = 'C:\Users\Public\oc-s3'
New-Item -ItemType Directory -Force $pub | Out-Null
Copy-Item $Exe "$pub\windows-spike.exe" -Force
icacls $pub /grant "${user}:(OI)(CI)(M)" | Out-Null
$cred = New-Object System.Management.Automation.PSCredential(".\$user", $sec)
foreach ($s in @($UserOnlySock, $OpenSock)) {
    $name = [IO.Path]::GetFileNameWithoutExtension($s)
    $p = Start-Process -FilePath "$pub\windows-spike.exe" -ArgumentList 'socket', 'connect', "`"$s`"" `
        -Credential $cred -WorkingDirectory $pub -RedirectStandardOutput "$pub\$name.txt" `
        -RedirectStandardError "$pub\$name.err" -Wait -PassThru -LoadUserProfile
    Log "as ${user}: $name exit=$($p.ExitCode): $(Get-Content "$pub\$name.txt" -Raw) $(Get-Content "$pub\$name.err" -Raw)"
}
Log "whoami check: $((Start-Process cmd -ArgumentList '/c','whoami','>',"$pub\whoami.txt" -Credential $cred -WorkingDirectory $pub -Wait -PassThru -LoadUserProfile).ExitCode) $(Get-Content "$pub\whoami.txt" -Raw)"

# --- wait while the unelevated side runs the AppContainer checks -------------------
'ready' | Set-Content (Join-Path $Out 'ready.flag')
$deadline = (Get-Date).AddMinutes(15)
while (-not (Test-Path (Join-Path $Out 'release.flag')) -and (Get-Date) -lt $deadline) { Start-Sleep 2 }

# --- undo everything --------------------------------------------------------------
Log (icacls 'C:\' /remove:g "*$Container" | Out-String)
Log (icacls 'C:\Program Files\nodejs' /remove:g "*$Container" /T /Q | Out-String)
Remove-LocalUser -Name $user
Get-CimInstance Win32_UserProfile | Where-Object { $_.LocalPath -like "*\$user*" } | Remove-CimInstance
Remove-Item $pub -Recurse -Force
Log "removed $user, its profile, $pub and both grants"
'finished' | Set-Content (Join-Path $Out 'finished.flag')
