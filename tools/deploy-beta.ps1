<#
  Despliegue del sistema de invitaciones en el proyecto Supabase EXCLUSIVO de MultiCast Studio.
  Lo ejecuta el responsable, no un asistente. Sin -Ejecutar solo muestra lo que haría.

    .\tools\deploy-beta.ps1 -ProjectRef <ref de 20 caracteres> -ClavesDir "$env:USERPROFILE\MultiCastStudio-licencias"
    .\tools\deploy-beta.ps1 -ProjectRef <ref> -ClavesDir <carpeta> -Ejecutar

  Requisitos: Supabase CLI (o npx), `supabase login` hecho, claves generadas y RESPALDADAS
  (tools/beta-keys.mjs). Se niega a usar un proyecto cuyo nombre no contenga «MultiCast».
#>
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-z0-9]{20}$')][string]$ProjectRef,
    [Parameter(Mandatory)][string]$ClavesDir,
    [switch]$Ejecutar
)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

$cli = if (Get-Command supabase -ErrorAction SilentlyContinue) { @('supabase') } else { @('npx', '--yes', 'supabase@2') }

# El proyecto debe llamarse «MultiCast…»: así nunca se despliega en TecniLauncher ni en otro ajeno
if ($Ejecutar) {
    $proyectos = & $cli[0] @($cli[1..($cli.Length)] + @('projects', 'list', '--output', 'json') | Where-Object { $_ }) | ConvertFrom-Json
    $p = $proyectos | Where-Object { ($_.ref ?? $_.id) -eq $ProjectRef }
    if (-not $p) { throw "No encuentro el proyecto $ProjectRef en tu cuenta (¿supabase login?)." }
    if ($p.name -notmatch '(?i)multicast') { throw "El proyecto $ProjectRef se llama «$($p.name)». El sistema de invitaciones solo va en el proyecto exclusivo de MultiCast Studio." }
    Write-Host "Proyecto: $($p.name) ($ProjectRef, $($p.region))"
}
function Invoke-Paso([string]$titulo, [string[]]$argumentos) {
    Write-Host "`n== $titulo" -ForegroundColor Cyan
    Write-Host ("   " + (($cli + $argumentos) -join ' '))
    if ($Ejecutar) {
        & $cli[0] @($cli[1..($cli.Length)] + $argumentos | Where-Object { $_ })
        if ($LASTEXITCODE -ne 0) { throw "Falló: $titulo" }
    }
}

# 0. claves: existen, son pareja y tienen copia verificada
$priv = Join-Path $ClavesDir 'clave-privada.hex'
$pub = Join-Path $ClavesDir 'clave-publica.hex'
if (-not (Test-Path $priv) -or -not (Test-Path $pub)) { throw "No hay claves en $ClavesDir. Genera y respalda primero (tools/beta-keys.mjs)." }
node tools/beta-keys.mjs huella $ClavesDir
if ($LASTEXITCODE -ne 0) { throw "Claves no válidas." }
$cfg = Get-Content assets/beta_access.json -Raw | ConvertFrom-Json
$pubHex = (Get-Content $pub -Raw).Trim()
if ($cfg.license_pubkey -and $cfg.license_pubkey -ne $pubHex) { throw "assets/beta_access.json tiene OTRA clave pública. Revisa antes de seguir." }

Invoke-Paso 'Vincular el proyecto' @('link', '--project-ref', $ProjectRef)
Invoke-Paso 'Vista previa de la migración (no aplica nada)' @('db', 'push', '--dry-run')
if ($Ejecutar) {
    $ok = Read-Host "`n¿Aplicar la migración al proyecto $ProjectRef? Escribe APLICAR"
    if ($ok -ne 'APLICAR') { throw 'Cancelado.' }
}
Invoke-Paso 'Aplicar la migración' @('db', 'push')

# secretos por archivo temporal (no quedan en el historial ni en la línea de comandos)
Write-Host "`n== Fijar los secretos de las funciones (MCS_LICENSE_SEED_HEX, MCS_LICENSE_PUBKEY_HEX)" -ForegroundColor Cyan
if ($Ejecutar) {
    $tmp = Join-Path $env:TEMP ("mcs-secretos-" + [guid]::NewGuid() + '.env')
    try {
        "MCS_LICENSE_SEED_HEX=$((Get-Content $priv -Raw).Trim())`nMCS_LICENSE_PUBKEY_HEX=$pubHex" | Set-Content -NoNewline -Encoding ascii $tmp
        & $cli[0] @($cli[1..($cli.Length)] + @('secrets', 'set', '--env-file', $tmp) | Where-Object { $_ })
        if ($LASTEXITCODE -ne 0) { throw 'Falló: secretos' }
    } finally { Remove-Item $tmp -Force -ErrorAction SilentlyContinue }
} else { Write-Host '   (archivo temporal con los dos valores → supabase secrets set --env-file → borrado)' }

Invoke-Paso 'Desplegar la función de activación' @('functions', 'deploy', 'multicast-beta-activate', '--no-verify-jwt')
Invoke-Paso 'Desplegar la función de administración' @('functions', 'deploy', 'multicast-beta-admin', '--no-verify-jwt')

Write-Host "`n== Después (manual, ver docs/beta/SUPABASE_DEPLOY.md):" -ForegroundColor Cyan
Write-Host '   1. Auth → desactivar «Allow new users to sign up»; crear el usuario administrador; insertarlo en multicast_beta_admins.'
Write-Host '   2. node tools/smoke-test-beta.mjs (con MCS_SUPABASE_URL y MCS_SUPABASE_PUBLISHABLE_KEY).'
Write-Host "   3. node tools/beta-keys.mjs configurar-app `"$ClavesDir`" $ProjectRef  y recompilar."
if (-not $Ejecutar) { Write-Host "`nVista previa: no se ha ejecutado nada. Añade -Ejecutar para desplegar." -ForegroundColor Yellow }
