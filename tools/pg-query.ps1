# Run one SQL statement against the database in .env (dev helper).
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools/pg-query.ps1 "select 1"
param(
    [Parameter(Mandatory = $true, Position = 0)][string]$Sql,
    [string]$Database = ""
)
$root = Split-Path -Parent $PSScriptRoot
$bin = if ($env:PGPORTABLE_DIR) { Join-Path $env:PGPORTABLE_DIR "pgsql\bin" } else { "C:\Users\Admin\AppData\Local\Temp\pgportable\pgsql\bin" }
$env:Path = "$bin;C:\Windows\system32;C:\Windows"
$line = Get-Content (Join-Path $root ".env") | Where-Object { $_ -match '^DATABASE_URL=' } | Select-Object -First 1
$url = ($line -replace '^DATABASE_URL=', '').Trim().Trim('"')
if ($url -notmatch '^postgres://([^:]+):([^@]+)@([^:/]+):(\d+)/(.+)$') { throw "DATABASE_URL in .env is not a postgres:// URL" }
$env:PGPASSWORD = $Matches[2]
$target = if ($Database) { $Database } else { $Matches[5] }
& "$bin\psql.exe" -h $Matches[3] -p $Matches[4] -U $Matches[1] -d $target -v ON_ERROR_STOP=1 -tAc $Sql
$env:PGPASSWORD = $null
