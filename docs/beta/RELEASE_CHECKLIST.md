# Lista de verificación antes de distribuir la beta

Cada punto necesita evidencia (salida de comando, captura o archivo).

## Código y compilación
- [ ] `git status` limpio; commit identificado (hash) y rama.
- [ ] Versión coherente en `Cargo.toml`, `assets/app.rc`, instalador y `CHANGELOG_BETA.md`.
- [ ] `cargo check` sin avisos nuevos · `cargo clippy` sin avisos nuevos · `cargo test` y pruebas `--ignored` de red pasan.
- [ ] Compilación **release** (`lto = "fat"`, `opt-level = 3`); nunca depuración.
- [ ] El ejecutable no depende de `VCRUNTIME140.dll`.
- [ ] Diagnóstico de rendimiento apagado por defecto (`MCS_DIAG` sin definir).

## Seguridad
- [ ] Búsqueda de secretos en el diff (claves, tokens, rutas personales).
- [ ] La clave privada de firma **no** está en el repositorio ni en `dist\`, y tiene copia de seguridad.
- [ ] `assets/update_pubkey.hex` coincide con la clave privada que se usará.
- [ ] Generar un paquete de diagnóstico con un perfil de prueba y revisar a mano que no tenga secretos.

## Acceso por invitación (ACCESS_SYSTEM.md)
- [ ] Copia de seguridad de TecniLauncher hecha, cifrada y validada (SHARED_PROJECT.md §4).
- [ ] Migración aplicada con `tools/apply-migration.mjs` (huella sin cambios) y funciones desplegadas en el proyecto compartido de TecniLauncher (SHARED_PROJECT.md §7). **No** se tocó la configuración de Auth.
- [ ] `tools/tecnilauncher-regression.mjs --comparar` sin regresiones.
- [ ] `node tools/smoke-test-beta.mjs` todo OK (y con `MCS_SMOKE_CODE`); `npm run test:pg` contra la base del proyecto antes de abrir la beta.
- [ ] Copia cifrada de las claves de autorizaciones verificada (`tools/beta-keys.mjs verificar`) y guardada en dos sitios.
- [ ] Secretos `MCS_LICENSE_SEED_HEX` y `MCS_LICENSE_PUBKEY_HEX` fijados; par de claves distinto del de actualizaciones y con copia de seguridad.
- [ ] `assets/beta_access.json` con `endpoint` (https) y `license_pubkey` rellenos **antes de compilar**; «Acerca de» no dice «no configurado».
- [ ] Prueba en máquina limpia: pantalla de activación → código de prueba → activa; reinicio sin Internet sigue activa; código revocado rechazado.
- [ ] `cd supabase/tests; npm test` pasa; `cargo test access::` pasa.
- [ ] Usuario administrador creado y en `multicast_beta_admins`; `node tools/beta-admin.mjs list` funciona.
- [ ] El ejecutable no contiene `service_role`, la clave anon ni claves privadas (`Select-String` sobre el .exe por `eyJ` y `sb_secret`).

## Artefactos
- [ ] `MultiCastStudio-<versión>-Setup.exe` y `-portable.exe` generados desde el mismo commit.
- [ ] SHA-256 de cada artefacto anotado (`Get-FileHash -Algorithm SHA256`).
- [ ] `latest.json` firmado con `firmar_version` y verificado por la app (en un canal de pruebas).
- [ ] (Recomendado) instalador firmado con Authenticode.

## Instalación (máquina limpia, Windows 10 y 11)
- [ ] Instalación inicial sin administrador; accesos directos; entrada en «Aplicaciones instaladas» con nombre, versión y editor.
- [ ] Aviso si falta WebView2; aviso en la app si falta FFmpeg.
- [ ] Actualización desde la versión anterior: una sola entrada, configuración conservada.
- [ ] El instalador se niega con MultiCast abierto.
- [ ] Desinstalación: sin programa ni accesos directos; `%APPDATA%\MultiCastStudio` conservado.

## Funcional
- [ ] Grabación de 30 y 60 min; emisión a uno y dos destinos locales; las dos a la vez.
- [ ] Cambios de escena repetidos; iniciar y detener repetido.
- [ ] Corte de conexión (reconexión) y fallo de FFmpeg.
- [ ] Memoria estable en la prueba larga.
- [ ] Prueba manual con una plataforma real (cuenta del responsable, con autorización).

## Distribución
- [ ] Canal elegido y autorizado (UPDATES.md); sin tokens en el código.
- [ ] Notas de versión y KNOWN_ISSUES revisados.
- [ ] Instrucciones para testers: instalar, FFmpeg, cómo enviar un paquete de diagnóstico.
- [ ] Autorización explícita para publicar.
