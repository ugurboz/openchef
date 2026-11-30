# Spike S3 experiments (task card R1.3). One command per part:
#   .\run.ps1 A   agent CLIs: locations, one turn, resume, stdin EOF   (real, logged-in turns)
#   .\run.ps1 B   Job Object tree kill: ping, claude, codex, agy        (real turns)
#   .\run.ps1 C   AF_UNIX socket: basics, ACL, stale socket
#   .\run.ps1 D   confinement: policy table and verification commands per mechanism
#   .\run.ps1 D-agents  one confined turn per CLI (needs the ACEs described in the findings)
#   .\run.ps1 E   keep-awake for 60 s
# Part C.9 (a second account) and the admin-only grants of Part D: elevated.ps1.
param([Parameter(Mandatory)] [ValidateSet('A', 'B', 'C', 'D', 'D-agents', 'E')] [string] $Part)
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
cargo build --release -q
$b = (Resolve-Path '.\target\release\windows-spike.exe').Path
Pop-Location
switch ($Part) {
    'A' {
        & $b cli where
        foreach ($r in 'claude', 'codex', 'agy') {
            foreach ($e in 'turn', 'resume', 'eof-idle', 'eof-mid') { "== $r $e"; & $b cli $r $e }
        }
        "== codex turn with the adapter's default binary name"; & $b cli codex turn default
    }
    'B' { foreach ($t in 'ping', 'claude', 'codex', 'agy') { foreach ($k in 'close', 'taskkill') { "== $t $k"; & $b tree $t $k } } }
    'C' { foreach ($e in 'basic', 'acl', 'stale') { "== $e"; & $b socket $e } }
    'D' {
        $sock = "$env:USERPROFILE\.openchef-spike\serve.sock"
        $srv = Start-Process $b -ArgumentList 'socket', 'serve', $sock, '--user-only' -PassThru -WindowStyle Hidden
        Start-Sleep 1
        try {
            foreach ($m in 'none', 'restricted', 'restricted2', 'lowil', 'appcontainer') {
                "== policy $m"; & $b confine policy $m
                "== verify $m"; & $b confine verify $m
            }
        } finally { Stop-Process -Id $srv.Id -Force }
    }
    'D-agents' { foreach ($m in 'appcontainer', 'restricted') { foreach ($c in 'claude', 'codex', 'agy') { "== $m $c"; & $b confine agent $m $c } } }
    'E' { & $b awake 60 }
}
