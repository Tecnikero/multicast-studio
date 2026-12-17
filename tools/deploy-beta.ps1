<#
  Despliegue del sistema de invitaciones de MultiCast Studio en el proyecto Supabase COMPARTIDO
  con TecniLauncher. Lo ejecuta el responsable, no un asistente. Sin -Ejecutar solo muestra lo que haría.
  Procedimiento completo y orden de pasos: docs/beta/SHARED_PROJECT.md

    .\tools\deploy-beta.ps1 -ProjectRef <ref> -NombreEsperado TecniLauncher -ClavesDir "$env:USERPROFILE\MultiCastStudio-licencias"
    .\tools\deploy-beta.ps1 -ProjectRef <ref> -NombreEsperado TecniLauncher -ClavesDir <carpeta> -Ejecutar

  Requisitos: Supabase CLI (o npx), `supabase login`, Node 20+, `npm install` en tools/, claves
  generadas y RESPALDADAS (tools/beta-keys.mjs), copia de seguridad de TecniLauncher hecha y
  verificada, y la huella de regresión guardada (tools/tecnilauncher-regression.mjs --guardar).

  Qué NO hace nunca: `supabase db push` (el historial remoto es de TecniLauncher), `config push`
  (cambiaría la configuración de Auth de TecniLauncher), tocar secretos que no empiecen por MCS_,
  ni desplegar funciones que no sean multicast-beta-*.
#>
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-z0-9]{20}$')][string]$ProjectRef,
    [Parameter(Mandatory)][string]$NombreEsperado,
    [Parameter(Mandatory)][string]$ClavesDir,
    [switch]$Ejecutar,
    [switch]$OmitirMigracion   # la migración ya se aplicó
)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

$cli = if (Get-Command supabase -ErrorAction SilentlyContinue) { @('supabase') } else { @('npx.cmd', '--yes', 'supabase@2') }
function Invoke-Cli([string[]]$argumentos) {
    $resto = if ($cli.Count -gt 1) { $cli[1..($cli.Count - 1)] } else { @() }
    & $cli[0] @($resto + $argumentos)
}

# 0. el proyecto es el que el responsable dice que es (nombre exacto)
if ($Ejecutar) {
    $p = (Invoke-Cli @('projects', 'list', '--output', 'json') | ConvertFrom-Json) | Where-Object { ($_.ref ?? $_.id) -eq $ProjectRef }
    if (-not $p) { throw "No encuentro el proyecto $ProjectRef en tu cuenta (¿supabase login?)." }
    if ($p.name -ne $NombreEsperado) { throw "El proyecto $ProjectRef se llama «$($p.name)», no «$NombreEsperado». No se hace nada." }
    Write-Host "Proyecto: $($p.name) ($ProjectRef, $($p.region))"
}

# 1. claves: existen, son pareja y coinciden con la app
$priv = Join-Path $ClavesDir 'clave-privada.hex'
$pub = Join-Path $ClavesDir 'clave-publica.hex'
if (-not (Test-Path $priv) -or -not (Test-Path $pub)) { throw "No hay claves en $ClavesDir. Genera y respalda primero (tools/beta-keys.mjs)." }
node tools/beta-keys.mjs huella $ClavesDir
if ($LASTEXITCODE -ne 0) { throw "Claves no válidas." }
$cfg = Get-Content assets/beta_access.json -Raw | ConvertFrom-Json
$pubHex = (Get-Content $pub -Raw).Trim()
if ($cfg.license_pubkey -and $cfg.license_pubkey -ne $pubHex) { throw "assets/beta_access.json tiene OTRA clave pública. Revisa antes de seguir." }

# 2. nada de MultiCast choca con lo que ya hay en el proyecto
Write-Host "`n== Comprobar nombres (funciones y secretos existentes)" -ForegroundColor Cyan
if ($Ejecutar) {
    $funcs = Invoke-Cli @('functions', 'list', '--project-ref', $ProjectRef, '--output', 'json') | ConvertFrom-Json
    $mc = @($funcs | Where-Object { $_.slug -like 'multicast-beta-*' })
    Write-Host "   Funciones existentes: $(@($funcs.slug) -join ', ')"
    if ($mc.Count) { Write-Host "   (multicast-beta-* ya existe: se actualizará)" -ForegroundColor Yellow }
    $secr = Invoke-Cli @('secrets', 'list', '--project-ref', $ProjectRef, '--output', 'json') | ConvertFrom-Json
    $ya = @($secr | Where-Object { $_.name -in 'MCS_LICENSE_SEED_HEX', 'MCS_LICENSE_PUBKEY_HEX', 'MCS_DB_URL' })
    if ($ya.Count) {
        $ok = Read-Host "   Ya existen secretos $(@($ya.name) -join ', '). ¿Sobrescribirlos? Escribe SOBRESCRIBIR"
        if ($ok -ne 'SOBRESCRIBIR') { throw 'Cancelado.' }
    }
} else { Write-Host '   (functions list / secrets list: solo nombres, sin valores)' }

# 3. migración: transacción + huella de TecniLauncher + confirmación (la herramienta pide la cadena de conexión)
Write-Host "`n== Migración (prueba con ROLLBACK y luego aplicar)" -ForegroundColor Cyan
Write-Host "   node tools/apply-migration.mjs --ref $ProjectRef --modo prueba"
Write-Host "   node tools/apply-migration.mjs --ref $ProjectRef --modo aplicar"
if ($Ejecutar -and -not $OmitirMigracion) {
    node tools/apply-migration.mjs --ref $ProjectRef --modo prueba
    if ($LASTEXITCODE -ne 0) { throw 'La prueba de la migración falló: no se aplica nada.' }
    node tools/apply-migration.mjs --ref $ProjectRef --modo aplicar
    if ($LASTEXITCODE -ne 0) { throw 'Migración no aplicada.' }
}

# 4. contraseña del rol dedicado (la pone el responsable) y secretos
Write-Host "`n== Rol multicast_beta_api y secretos MCS_*" -ForegroundColor Cyan
Write-Host '   En el editor SQL del panel (una vez): alter role multicast_beta_api login password ''<generada por tu gestor de contraseñas>'';'
Write-Host '   MCS_DB_URL = cadena del «Transaction pooler» (puerto 6543) con usuario multicast_beta_api.<ref> y esa contraseña.'
if ($Ejecutar) {
    $sec = Read-Host '   Pega MCS_DB_URL (no se muestra)' -AsSecureString
    $dbUrl = [System.Net.NetworkCredential]::new('', $sec).Password
    if ($dbUrl -notmatch "^postgres(ql)?://multicast_beta_api\.${ProjectRef}:[^@]+@[^/]+:6543/postgres(\?.*)?$") {
        throw 'MCS_DB_URL no tiene el formato esperado (usuario multicast_beta_api.<ref>, puerto 6543). No se guarda nada.'
    }
    $tmp = Join-Path $env:TEMP ("mcs-secretos-" + [guid]::NewGuid() + '.env')
    try {
        "MCS_LICENSE_SEED_HEX=$((Get-Content $priv -Raw).Trim())`nMCS_LICENSE_PUBKEY_HEX=$pubHex`nMCS_DB_URL=$dbUrl" | Set-Content -NoNewline -Encoding ascii $tmp
        Invoke-Cli @('secrets', 'set', '--project-ref', $ProjectRef, '--env-file', $tmp)
        if ($LASTEXITCODE -ne 0) { throw 'Falló: secretos' }
    } finally { Remove-Item $tmp -Force -ErrorAction SilentlyContinue; $dbUrl = $null }
} else { Write-Host '   (archivo temporal con MCS_LICENSE_SEED_HEX, MCS_LICENSE_PUBKEY_HEX y MCS_DB_URL → secrets set → borrado)' }

# 5. funciones (solo las de MultiCast)
foreach ($f in 'multicast-beta-activate', 'multicast-beta-admin') {
    Write-Host "`n== Desplegar $f" -ForegroundColor Cyan
    Write-Host "   supabase functions deploy $f --project-ref $ProjectRef --no-verify-jwt"
    if ($Ejecutar) {
        Invoke-Cli @('functions', 'deploy', $f, '--project-ref', $ProjectRef, '--no-verify-jwt')
        if ($LASTEXITCODE -ne 0) { throw "Falló: $f" }
    }
}

Write-Host "`n== Después (manual, ver docs/beta/SHARED_PROJECT.md):" -ForegroundColor Cyan
Write-Host '   1. Insertar el UUID de tu usuario de TecniLauncher en multicast.multicast_beta_admins (editor SQL).'
Write-Host '   2. node tools/smoke-test-beta.mjs   y   node tools/tecnilauncher-regression.mjs --comparar <archivo de antes>'
Write-Host "   3. node tools/beta-keys.mjs configurar-app `"$ClavesDir`" $ProjectRef  y recompilar."
if (-not $Ejecutar) { Write-Host "`nVista previa: no se ha ejecutado nada. Añade -Ejecutar para desplegar." -ForegroundColor Yellow }
