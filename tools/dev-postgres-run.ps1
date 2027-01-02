# Run the portable local Postgres in the foreground (start this as a background
# process). Git Bash / MSYS environment variables are removed first, because
# PostgreSQL child processes fail with 0xC0000142 when they inherit them.
$base = if ($env:PGPORTABLE_DIR) { $env:PGPORTABLE_DIR } else { "C:\Users\Admin\AppData\Local\Temp\pgportable" }
$bin = Join-Path $base "pgsql\bin"
$data = Join-Path $base "data"
Get-ChildItem env: | Where-Object {
    $_.Name -match '^(MSYS|MINGW|CYGWIN|ORIGINAL_PATH|HOSTTYPE|OSTYPE|MACHTYPE|TERM|LC_|LANG)'
} | ForEach-Object { Remove-Item "env:$($_.Name)" -ErrorAction SilentlyContinue }
$env:Path = "$bin;C:\Windows\system32;C:\Windows;C:\Windows\System32\Wbem"
Write-Host "starting postgres on 127.0.0.1:5432"
& "$bin\postgres.exe" -D $data -p 5432 -h 127.0.0.1
