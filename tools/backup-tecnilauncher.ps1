<#
  Respaldo completo de la base de TecniLauncher con pg_dump 17 y validación restaurando en un
  PostgreSQL 17 local y desechable. Solo LEE producción. Lo ejecuta el responsable.

    .\tools\backup-tecnilauncher.ps1 [-Destino "$env:USERPROFILE\Respaldos-TecniLauncher"]

  Requisito: herramientas de PostgreSQL 17 (pg_dump, pg_restore, psql, initdb, pg_ctl):
    winget install PostgreSQL.PostgreSQL.17
  Pide la cadena de conexión (Connect -> Session pooler, rol postgres) sin mostrarla; no la guarda.
#>
param([string]$Destino = (Join-Path $env:USERPROFILE 'Respaldos-TecniLauncher'))
$ErrorActionPreference = 'Stop'

$bin = Get-ChildItem 'C:\Program Files\PostgreSQL\*\bin\pg_dump.exe' -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1
if (-not $bin) { throw 'No encuentro pg_dump. Instala: winget install PostgreSQL.PostgreSQL.17' }
$bin = $bin.DirectoryName
& "$bin\pg_dump.exe" --version

$repo = Split-Path $PSScriptRoot -Parent
New-Item -ItemType Directory -Force $Destino | Out-Null
if ((Resolve-Path $Destino).Path.StartsWith((Resolve-Path $repo).Path)) { throw 'El destino no puede estar dentro del repositorio.' }

$sec = Read-Host 'Cadena de conexión de TecniLauncher (no se muestra)' -AsSecureString
$env:PGDATABASE = [System.Net.NetworkCredential]::new('', $sec).Password   # libpq acepta la URI aquí
if ($env:PGDATABASE -notmatch '^postgres(ql)?://') { throw 'Cadena no válida.' }
$env:PGSSLMODE = 'require'
$stamp = Get-Date -Format 'yyyyMMdd-HHmm'
$dump = Join-Path $Destino "tecnilauncher-$stamp.dump"
$conteo = "select n.nspname||'.'||c.relname, (xpath('/row/n/text()', query_to_xml(format('select count(*) n from %I.%I', n.nspname, c.relname), false, true, '')))[1]::text from pg_class c join pg_namespace n on n.oid=c.relnamespace where c.relkind='r' and n.nspname in ('public','auth') order by 1"

try {
    Write-Host "`n== Conteo de filas en producción (solo lectura)"
    $prod = & "$bin\psql.exe" -d $env:PGDATABASE -At -F '|' -v ON_ERROR_STOP=1 -c "begin read only; $conteo; commit;" | Where-Object { $_ -and $_ -notin 'BEGIN', 'COMMIT' }
    if ($LASTEXITCODE -ne 0) { throw 'No pude leer producción.' }

    Write-Host "== pg_dump (formato custom, completo)"
    & "$bin\pg_dump.exe" -d $env:PGDATABASE --format=custom --compress=9 --no-owner --no-privileges -f $dump
    if ($LASTEXITCODE -ne 0) { throw 'pg_dump falló.' }
} finally { Remove-Item Env:PGDATABASE -ErrorAction SilentlyContinue; $sec.Dispose() }

$hash = (Get-FileHash $dump -Algorithm SHA256).Hash
"$hash  $(Split-Path $dump -Leaf)" | Set-Content "$dump.sha256"
icacls $dump /inheritance:r /grant:r "$($env:USERNAME):F" | Out-Null

Write-Host "== Restauración de prueba en PostgreSQL local desechable"
$tmp = Join-Path $env:TEMP "tl-restore-$stamp"
$port = Get-Random -Minimum 25000 -Maximum 40000
& "$bin\initdb.exe" -D "$tmp\data" -U postgres -A trust -E UTF8 | Out-Null
& "$bin\pg_ctl.exe" start -D "$tmp\data" -w -l "$tmp\log.txt" -o "-p $port -c listen_addresses=127.0.0.1" | Out-Null
try {
    $loc = @('-h', '127.0.0.1', '-p', $port, '-U', 'postgres')
    # roles y extensiones propios de Supabase que la copia referencia
    & "$bin\psql.exe" @loc -d postgres -q -c "create role anon; create role authenticated; create role service_role; create role supabase_admin; create role supabase_auth_admin; create role authenticator; create role dashboard_user; create role supabase_storage_admin; create database tl;" | Out-Null
    & "$bin\pg_restore.exe" @loc -d tl --no-owner --no-privileges -n public -n auth $dump 2> "$tmp\restore-errores.txt"
    $local = & "$bin\psql.exe" @loc -d tl -At -F '|' -c $conteo
    $dif = Compare-Object $prod $local
    if ($dif) {
        Write-Host 'DIFERENCIAS de filas (producción <= / local =>):' -ForegroundColor Red; $dif | Format-Table | Out-String | Write-Host
        Write-Host "Errores de restauración: $tmp\restore-errores.txt"
        throw 'La restauración no coincide.'
    }
    Write-Host "OK: $($prod.Count) tablas (public, auth) restauradas con el mismo número de filas." -ForegroundColor Green
} finally {
    & "$bin\pg_ctl.exe" stop -D "$tmp\data" -m fast -w | Out-Null
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host "`nRespaldo: $dump`nSHA-256: $hash`nCífralo (7-Zip AES-256) y guárdalo en dos sitios fuera del PC."
