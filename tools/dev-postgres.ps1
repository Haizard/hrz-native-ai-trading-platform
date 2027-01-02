# Local dev Postgres helper (PowerShell) for a portable server in the temp folder.
#
#   1. powershell -NoProfile -ExecutionPolicy Bypass -File tools/dev-postgres.ps1 init
#   2. Start tools/dev-postgres-run.ps1 in its own background terminal
#   3. powershell -NoProfile -ExecutionPolicy Bypass -File tools/dev-postgres.ps1 createdb
#   4. ./target/debug/xtask.exe migrate
#
# Reads DATABASE_URL from .env and never prints the password. Git Bash starts
# Postgres children with Git's DLLs on PATH and the backends then fail with
# 0xC0000142, which is why the server runs from dev-postgres-run.ps1 instead.
param(
    [Parameter(Position = 0)]
    [ValidateSet("init", "createdb", "stop", "status")]
    [string]$Action = "status"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$base = if ($env:PGPORTABLE_DIR) { $env:PGPORTABLE_DIR } else { "C:\Users\Admin\AppData\Local\Temp\pgportable" }
$bin = Join-Path $base "pgsql\bin"
$data = Join-Path $base "data"

$env:Path = "$bin;C:\Windows\system32;C:\Windows;C:\Windows\System32\Wbem"

$line = Get-Content (Join-Path $root ".env") | Where-Object { $_ -match '^DATABASE_URL=' } | Select-Object -First 1
$url = ($line -replace '^DATABASE_URL=', '').Trim().Trim('"')
if ($url -notmatch '^postgres://([^:]+):([^@]+)@([^:/]+):(\d+)/(.+)$') {
    throw "DATABASE_URL in .env is not a postgres:// URL"
}
$user = $Matches[1]; $pass = $Matches[2]; $hostName = $Matches[3]; $port = $Matches[4]; $db = $Matches[5]

switch ($Action) {
    "init" {
        $pwfile = New-TemporaryFile
        Set-Content -Path $pwfile -Value $pass -NoNewline
        & (Join-Path $bin "initdb.exe") -D $data -U $user --pwfile="$pwfile" -A scram-sha-256 -E UTF8 --locale=C
        Remove-Item $pwfile
    }
    "createdb" {
        $env:PGPASSWORD = $pass
        & (Join-Path $bin "createdb.exe") -h $hostName -p $port -U $user $db
        if ($LASTEXITCODE -ne 0) { Write-Host "database $db already exists" }
        $env:PGPASSWORD = $null
    }
    "stop" {
        & (Join-Path $bin "pg_ctl.exe") -D $data -m fast stop
    }
    "status" {
        & (Join-Path $bin "pg_ctl.exe") -D $data status
    }
}
