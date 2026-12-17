# MultiCast Studio en el proyecto Supabase de TecniLauncher (fase 1.7)

Estado: **preparado y probado en local; NADA aplicado en producción**. No se ejecutó ninguna
migración en TecniLauncher, no se desplegaron funciones, no se crearon secretos ni usuarios.
La inspección de TecniLauncher fue de solo lectura y solo de catálogo (sin leer datos de usuarios).

Decisión: el plan Free permite 2 proyectos activos. eSportDeck (Google Play) necesita el suyo, así
que MultiCast comparte el de TecniLauncher, aislado por esquema, rol y nombres.

## 1. Informe de compatibilidad

Inspección del 17/12/2026 (catálogo de PostgreSQL y herramientas de Supabase en modo lectura):

| Aspecto | TecniLauncher | ¿Conflicto con MultiCast? |
|---|---|---|
| PostgreSQL | 17, 14 MB de 500 MB | No (MultiCast usa kilobytes) |
| Migraciones | 7 en el historial (la última, 20261212171812); muchas tablas creadas desde el panel | Versión 20261216120000 posterior y distinta. **`supabase db push` desde este repo fallaría** (historial ajeno) → se aplica con `tools/apply-migration.mjs` |
| Esquemas | auth, cron, extensions, graphql, graphql_public, public, realtime, storage, supabase_migrations, vault | No existe `multicast` |
| Tablas | 18 en public, todas con RLS | Ninguna `multicast*` |
| Funciones | 30 en public (amigos_*, juego_*, skins_firma_*, perfiles compartidos…), todas definer | Ningún nombre coincide |
| Roles | los de Supabase | No existe `multicast_beta_api` |
| Extensiones | pgcrypto 1.3 (en extensions), uuid-ossp, pg_stat_statements, pg_cron, supabase_vault | `create extension if not exists pgcrypto` no hace nada |
| Privilegios por defecto | en public, todo lo nuevo se concede a anon/authenticated/service_role | **Por eso MultiCast sale de public**: en su esquema propio no aplican |
| PUBLIC | solo USAGE en public; ninguna función ni tabla abierta a PUBLIC | El rol nuevo no hereda nada útil (comprobado) |
| Disparadores / event triggers | ninguno propio en public/auth; solo los de Supabase | No |
| pg_cron | 1 tarea (limpieza de perfiles compartidos) | No |
| Edge Functions | yggdrasil, sesiones, social (verify_jwt=false) | Nombres `multicast-beta-*` distintos |
| Storage | sin buckets | No se usa |
| Auth | 6 usuarios, registro abierto | MultiCast **no cambia nada de Auth** |

Avisos de seguridad que ya existían en TecniLauncher (no son de MultiCast y no se tocan):
- 3 funciones definer ejecutables por anon (contar_editor, crear/obtener_perfil_compartido);
- protección de contraseñas filtradas desactivada;
- 12 tablas con RLS y sin políticas (informativo).

El proyecto independiente «MultiCast Studio» está **vacío** (sin migraciones, funciones, tablas,
usuarios ni secretos): no hay nada que conservar.

## 2. Cambios hechos para compartir el proyecto

| Antes (proyecto propio) | Ahora (compartido) |
|---|---|
| Tablas y funciones en `public` | Esquema propio **`multicast`**, no expuesto por la API REST |
| Funciones ejecutables por `service_role` | Rol propio **`multicast_beta_api`**: solo USAGE en `multicast` y EXECUTE en las 10 funciones de la API; sin acceso a ninguna tabla (ni de MultiCast ni de TecniLauncher); no hereda ningún rol |
| Edge Functions con la clave secreta del proyecto (acceso total) | Conexión directa con ese rol por el pooler (secreto `MCS_DB_URL`); **no usan la clave secreta** |
| `config.toml` con `[auth] enable_signup=false` | Sin `[auth]`: nunca debe cambiar la configuración de TecniLauncher |
| `supabase db push` | `tools/apply-migration.mjs`: transacción + huella de todo lo ajeno + ROLLBACK automático |
| Sin reversión | `supabase/rollback/20261216120000_multicast_beta_access.down.sql` |
| `deploy-beta.ps1` exigía «MultiCast» en el nombre | Exige el nombre exacto que indiques (`-NombreEsperado TecniLauncher`) y solo toca `MCS_*` y `multicast-beta-*` |

La migración **solo crea**: esquema `multicast`, rol `multicast_beta_api`, 4 tablas, 12 funciones,
índices y permisos sobre esos objetos. No contiene `drop`, `alter` ni `grant` sobre nada ajeno
(lo verifica además la huella en cada aplicación).

## 3. Riesgos de compartir

| Riesgo | Impacto | Mitigación |
|---|---|---|
| **Secretos de Edge Functions compartidos por todo el proyecto** | Las funciones de TecniLauncher pueden leer `MCS_LICENSE_SEED_HEX` y `MCS_DB_URL`; las de MultiCast pueden leer la clave secreta de TecniLauncher | El código de MultiCast no lee la clave secreta. Quien despliega funciones es el mismo responsable. Opcional más adelante: mover la semilla a Vault |
| Clave secreta / service_role de TecniLauncher filtrada | Acceso total, también a `multicast` | Rotar en el panel (afecta a los dos productos) |
| Cuotas compartidas (500 MB, 500 000 invocaciones, 5 GB de salida, 50 000 MAU) | Una punta de uno afecta al otro | MultiCast: ~1 invocación por tester y semana, < 1 KB. Revisar el panel de uso |
| Conexiones del pooler | Pocas en Free | `max` 3 y 2 por instancia, cierre por inactividad a los 20 s |
| Caída o pausa de TecniLauncher | Activaciones nuevas fallan | Las apps ya activadas siguen sin conexión hasta 30 días |
| Auth compartido | El administrador es un usuario de TecniLauncher | Usar **tu cuenta existente** (su UUID en `multicast.multicast_beta_admins`); no se crea ningún usuario. El registro de TecniLauncher sigue abierto, pero ser usuario no da acceso: hace falta estar en la lista |
| Nueva contraseña (rol `multicast_beta_api`) | Si se filtra, solo permite llamar a las funciones de MultiCast (que tienen límites) | Generada por gestor de contraseñas; rotarla con `alter role … password` |
| **Historial de migraciones compartido** | Tras aplicar, el historial remoto tiene 20261216120000. Si TecniLauncher usa `supabase db push` desde su repo, fallará por versión remota desconocida | Copiar `supabase/migrations/20261216120000_multicast_beta_access.sql` (sin cambios) a la carpeta de migraciones del repo de TecniLauncher, o, si TecniLauncher no usa la CLI, no hace falta nada |
| `supabase db pull` en TecniLauncher | Arrastraría el esquema `multicast` a sus migraciones | No usar `db pull` sin excluir `multicast`, o asumirlo |
| IP para los límites | Viene de `x-forwarded-for` (la pone la pasarela de Supabase) | Igual que antes |
| Error humano al desplegar | Desplegar en el proyecto equivocado | Nombre exacto + ref + confirmaciones escritas |

## 4. Copia de seguridad de TecniLauncher (antes de cualquier cambio)

El plan Free **no tiene copias descargables** desde el panel. La migración es aditiva y
transaccional, y la reversión es el camino normal de vuelta; la copia es para desastres.

Hace falta `pg_dump` 17 (los binarios de las pruebas no lo incluyen y la CLI de Supabase lo
ejecuta con Docker, que no está instalado). Opciones:

**A. Supabase CLI + Docker Desktop (recomendada por Supabase)**
```powershell
$env:TL_DB = "<cadena del Session pooler, rol postgres>"   # Connect → Session pooler; no la guardes en archivos
supabase db dump --db-url $env:TL_DB -f tl-roles.sql --role-only
supabase db dump --db-url $env:TL_DB -f tl-esquema.sql
supabase db dump --db-url $env:TL_DB -f tl-datos.sql --use-copy --data-only
```

**B. Herramientas de PostgreSQL 17** — automatizado con `.\tools\backup-tecnilauncher.ps1` (dump, restauración local y conteo de filas). A mano (instalador oficial; basta el componente
«Command Line Tools»):
```powershell
pg_dump $env:TL_DB --format=custom --no-owner --no-privileges -f "tl-$(Get-Date -Format yyyyMMdd-HHmm).dump"
pg_restore --list tl-*.dump | Measure-Object -Line      # el archivo se lee y lista objetos
```

Además, sin herramientas: anotar la configuración de Auth (Authentication → Providers/URL),
los **nombres** de los secretos (`supabase secrets list`), las Edge Functions (su código está en
el repo de TecniLauncher) y la tarea de pg_cron.

Cómo guardarla (contiene correos y datos de usuarios):
- cifrada (p. ej. 7-Zip AES-256) con contraseña del gestor de contraseñas, nunca junto al archivo;
- en dos sitios fuera del PC; borrar la copia sin cifrar;
- nunca dentro de ningún repositorio.

Validar la restauración (sin tocar producción): con Docker, `supabase start` en una carpeta
vacía y restaurar `tl-esquema.sql` + `tl-datos.sql` en esa base local; comparar el número de filas
de las tablas principales. Mínimo imprescindible: `pg_restore --list` sin errores.

Además, guardar la huella externa antes de empezar:
`node tools/tecnilauncher-regression.mjs --guardar "$env:USERPROFILE\tl-antes.json"`.

Huella de catálogo de referencia (tomada en solo lectura): `docs/beta/tecnilauncher-huella-base.json`.

## 5. Pruebas de regresión preparadas

| Prueba | Dónde | Qué garantiza |
|---|---|---|
| Huella de catálogo (13 categorías: tablas, columnas, restricciones, índices, políticas, funciones y sus permisos, disparadores, esquemas, privilegios por defecto, roles, extensiones, event triggers, publicaciones) | `supabase/sql/tecnilauncher_fingerprint.sql`, la usa `apply-migration.mjs` antes y después **dentro de la transacción** | Si la migración cambiara cualquier objeto ajeno, ROLLBACK automático |
| Comprobaciones del esquema nuevo | `apply-migration.mjs` | RLS forzado; ningún rol de la API con acceso a `multicast`; nada ejecutable por PUBLIC; el rol no toca tablas; el rol no puede ejecutar funciones ajenas; 12 funciones |
| Regresión externa (solo lectura, clave publicable) | `tools/tecnilauncher-regression.mjs` | Las 6 tablas de lectura pública responden igual; Auth sano; registro y proveedores sin cambios; `multicast` invisible por REST |
| PostgreSQL 17 real con esquema simulado de TecniLauncher | `supabase/tests/pg_real.test.mjs` (16 pruebas) | Ver §6 |
| Smoke test de MultiCast | `tools/smoke-test-beta.mjs` | Función pública, API sin acceso, esquema no expuesto, admin 401/403 |

## 6. Prueba real de concurrencia (sin producción)

`cd supabase/tests; npm install; npm run test:pg` levanta un PostgreSQL 17.12 local y desechable
con lo que trae Supabase (roles, privilegios por defecto, auth, historial) y un esquema parecido al
de TecniLauncher (tablas con RLS y políticas, funciones definer concedidas a anon, disparador,
datos). Resultado actual: **16/16**:
- la herramienta deshace todo si la migración tocara una columna o un permiso ajeno;
- modo prueba sin rastro; aplicar sin confirmar → ROLLBACK; aplicar dos veces → rechazado;
- tras aplicar: **huella y datos de TecniLauncher idénticos**; anon sigue leyendo perfiles y
  ejecutando `contar_editor` como antes;
- el rol `multicast_beta_api` no puede leer ni escribir tablas de TecniLauncher, auth, historial,
  ni ejecutar sus funciones, ni leer las tablas propias, ni crear objetos;
- concurrencia **a través del rol dedicado**: 60 instalaciones contra 5 plazas → 5; misma
  instalación 25 veces → 1 plaza; 10 rondas mixtas; revocar durante activaciones → contador = filas;
- reversión: elimina todo lo de MultiCast, **huella y datos idénticos a los de antes**, y se puede
  volver a aplicar.

## 7. Procedimiento de migración (lo ejecutas tú, con autorización)

1. Copia de seguridad (§4) y huella externa (`--guardar`).
2. Claves Ed25519 generadas y respaldadas (SUPABASE_DEPLOY.md §Claves).
3. `cd tools; npm install`.
4. Vista previa sin efectos: `.\tools\deploy-beta.ps1 -ProjectRef <ref> -NombreEsperado TecniLauncher -ClavesDir <carpeta>`.
5. `node tools/apply-migration.mjs --ref <ref> --modo prueba` (pide la cadena de conexión del rol
   postgres sin mostrarla; aplica, compara huellas, comprueba seguridad y **deshace**).
6. `node tools/apply-migration.mjs --ref <ref> --modo aplicar` → escribir `APLICAR`.
7. Editor SQL del panel: `alter role multicast_beta_api login password '<del gestor>';`
8. `.\tools\deploy-beta.ps1 … -Ejecutar` (repite las comprobaciones, pide `MCS_DB_URL` sin
   mostrarla, fija los 3 secretos `MCS_*` y despliega las 2 funciones). Si ya aplicaste en 5–6, la
   migración dirá «ya está aplicada» y el script se detiene: en ese caso fija secretos y despliega
   con los comandos que muestra la vista previa.
9. Editor SQL: `insert into multicast.multicast_beta_admins (user_id, note) values ('<UUID de tu usuario>', 'administrador');`
10. `node tools/smoke-test-beta.mjs` y `node tools/tecnilauncher-regression.mjs --comparar "$env:USERPROFILE\tl-antes.json"`.
11. Si TecniLauncher usa la CLI: copiar el archivo de la migración a su repo (§3).
12. `node tools/beta-keys.mjs configurar-app <carpeta> <ref>` y recompilar MultiCast.

## 8. Reversión

- **Durante la migración**: cualquier fallo o huella distinta → ROLLBACK automático; no queda nada.
- **Después** (quitar MultiCast por completo):
  1. `supabase functions delete multicast-beta-activate --project-ref <ref>` (y `multicast-beta-admin`);
  2. `supabase secrets unset MCS_LICENSE_SEED_HEX MCS_LICENSE_PUBKEY_HEX MCS_DB_URL --project-ref <ref>`;
  3. `node tools/apply-migration.mjs --ref <ref> --modo revertir` → escribir `REVERTIR` (borra el
     esquema `multicast`, el rol y la fila del historial; comprueba que la huella de TecniLauncher
     no cambia; no toca pgcrypto).
  4. `tools/tecnilauncher-regression.mjs --comparar` otra vez.
- Las apps ya activadas siguen hasta que caduque su autorización (≤ 30 días).

## 9. Qué requiere tu autorización

| Acción | Quién | Estado |
|---|---|---|
| Copia de seguridad de TecniLauncher | tú | pendiente |
| Generar y respaldar las claves Ed25519 | tú | pendiente (no consta que se generaran) |
| `apply-migration --modo prueba` contra producción (crea y deshace en una transacción; bloqueos breves) | tú / con tu autorización | pendiente |
| `apply-migration --modo aplicar` | tú / con tu autorización | pendiente |
| Contraseña y LOGIN del rol `multicast_beta_api` | tú | pendiente |
| Secretos `MCS_*` y despliegue de las 2 funciones | tú / con tu autorización | pendiente |
| Añadir tu UUID a `multicast_beta_admins` | tú | pendiente |
| Copiar la migración al repo de TecniLauncher (si usa la CLI) | tú | pendiente |
| Pausar o borrar el proyecto vacío «MultiCast Studio» para liberar la plaza de eSportDeck | **solo tú** (desde el panel) | pendiente |
| Push a GitHub, compilación con el endpoint, publicar instalador | con tu autorización | pendiente |
