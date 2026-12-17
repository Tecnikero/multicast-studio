# Sistema de acceso a la beta (invitaciones)

Estado: **implementado y probado en local; NO desplegado**. Ninguna migración se ejecutó en
Supabase, no se desplegó ninguna función y no se generaron claves de producción.

## Arquitectura

```
MultiCast (Rust) ──HTTPS──► Edge Function multicast-beta-activate ──rol multicast_beta_api (pooler)──► funciones SQL multicast.* ──► tablas (RLS, sin acceso)
                              (pública, sin JWT; firma autorizaciones Ed25519)
Administrador ──login Supabase Auth──► Edge Function multicast-beta-admin (JWT + lista de admins) ──► funciones SQL
```

- El ejecutable solo conoce la **URL de la función** y la **clave pública** Ed25519 de las
  autorizaciones (`assets/beta_access.json`). No lleva `service_role`, ni la clave anon, ni
  claves privadas.
- Toda la lógica de validación está en el servidor (funciones SQL `security definer`).
- Código: `supabase/migrations/20261216120000_multicast_beta_access.sql`,
  `supabase/functions/_shared/multicast_beta.ts`, `supabase/functions/multicast-beta-activate/`,
  `supabase/functions/multicast-beta-admin/`, `src/access.rs`, `tools/beta-admin.mjs`.

## Base de datos

| Tabla | Contenido |
|---|---|
| `multicast_beta_invites` | `id`, `code_hash` (único), `status` (`active`/`revoked`), `max_activations`, `activation_count`, `created_at`, `expires_at` (límite para canjear), `revoked_at`, `created_by`, `label` |
| `multicast_beta_activations` | `id`, `invite_id`, `installation_id_hash`, `client_version`, `activated_at`, `revoked_at`, `last_validation_at`; único `(invite_id, installation_id_hash)` |
| `multicast_beta_rate` | ventanas de límite de solicitudes (hash de IP, hash de instalación, admin) |
| `multicast_beta_admins` | `user_id` de Supabase Auth autorizados a administrar |

Diferencias con la propuesta inicial:
- `expired` no es un estado guardado sino calculado (`expires_at`), para que no haga falta un
  proceso programado.
- Se añadieron las tablas de límites y de administradores.

Garantías:
- **RLS activado y forzado sin políticas**, y `revoke all` a `anon`/`authenticated`: la API
  pública no lee ni escribe nada (probado).
- Todo en el esquema propio `multicast`, no expuesto por la API REST. Funciones ejecutables
  **solo por el rol `multicast_beta_api`** (las Edge Functions); ni anon, ni authenticated, ni
  service_role (probado). El rol no puede leer ninguna tabla directamente.
- **Activación atómica**: `select … for update` sobre la invitación y contador en la misma
  transacción. Además, el `CHECK (activation_count <= max_activations)` hace imposible superar
  el límite aunque hubiera un error de lógica (probado).
- **Idempotente**: la misma instalación recibe su activación existente (con este u otro código)
  sin consumir plazas.

### Códigos

- 25 caracteres Crockford base32 aleatorios (`gen_random_bytes`, 125 bits), formato
  `MCS-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX`.
- Normalización antes del hash: mayúsculas, solo `[0-9A-Z]`, sin prefijo `MCS`,
  `O→0` e `I/L→1`.
- Se guarda `SHA-256("multicast-beta-v1:" + normalizado)`. **Por qué basta SHA-256**: los hashes
  lentos (bcrypt, Argon2) protegen secretos de poca entropía elegidos por personas. Con 125 bits
  aleatorios no hay diccionario: probar 2^125 valores es inalcanzable aunque cada intento cueste
  un nanosegundo. Así se puede buscar por índice único sin recorrer la tabla.
- El código en claro solo se muestra al crearlo.

## Activación

`POST https://<ref>.supabase.co/functions/v1/multicast-beta-activate`

| Acción | Entrada | Salida |
|---|---|---|
| `ping` | — | `{ok:true}` (indicador de conexión) |
| `activate` | `code`, `installation_id` (64 hex), `client_version` | `{ok:true, license, expires_at}` o `{ok:false, error: invalid_code│expired│full}` |
| `renew` | `activation_id`, `installation_id`, `client_version` | `{ok:true, license}` o `{ok:false, error: revoked}` |

- Errores transversales: `400 bad_request`, `429 rate_limited`, `503 unavailable` (sin detalles
  internos).
- **Revocado e inexistente dan la misma respuesta** (`invalid_code`), para no revelar qué
  códigos existieron.
- **Límites**: 30 solicitudes por hora por IP (se guarda su hash) y 12 por hora por instalación.
  Con 125 bits, la fuerza bruta no es viable aunque no hubiera límites.
- **Registros**: la función no registra códigos, identificadores ni autorizaciones; solo un
  mensaje genérico si falla.

## Autorización local

Sobre `{"datos": "<JSON>", "firma": "<Ed25519 hex>"}`, guardado en
`%APPDATA%\MultiCastStudio\licencia-beta.json`. Contenido de `datos`:

```json
{"v":1,"id":"<uuid de la autorización>","activation":"<uuid>","install":"<sha256 del id de instalación>",
 "product":"multicast-studio","scope":"beta","iat":…,"renew_after":…,"exp":…}
```

Al iniciar, MultiCast comprueba, **sin conexión**:
- la firma (clave pública incluida en el ejecutable),
- el producto y el alcance,
- la instalación,
- que no haya caducado,
- y que la fecha de Windows no sea anterior a la de emisión.

Si algo falla, muestra la pantalla de activación con el motivo. **Nunca se borran escenas ni
ajustes.**

## Identificador de instalación

- 32 bytes aleatorios del generador del sistema, creados en la primera ejecución y guardados en
  `%APPDATA%\MultiCastStudio\instalacion.id`.
- No usa MAC, disco, CPU ni datos personales. El servidor solo guarda su SHA-256.
- Lo comparten la versión instalada y la portable, y sobrevive a las actualizaciones: el
  archivo no está junto al ejecutable.
- **Reinstalar Windows o borrar `%APPDATA%\MultiCastStudio`** crea una instalación nueva, que
  necesita una plaza libre del código (o un código nuevo). El administrador puede liberar la
  plaza anterior (`revoke-activation --free`).
- Copiar la carpeta de datos a otro equipo copia también la activación: es un límite asumido
  al no usar identificación del hardware.

## Funcionamiento sin conexión, renovación y revocación (política de la beta)

| | |
|---|---|
| Validez de cada autorización | **30 días** |
| Renovación | desde el **día 7**, al abrir MultiCast, en segundo plano. Si no hay conexión, no pasa nada y se reintenta en el siguiente inicio |
| Periodo de gracia | hasta el día 30: **hasta ~23 días sin conexión** después del día 7 |
| Al caducar | pantalla de activación con «Renovar» (necesita conexión) |

**Limitación (explícita): una autorización válida no se puede revocar al momento mientras el
usuario siga sin conexión.**
- Al revocar una invitación o una instalación, deja de renovarse.
- Si el servidor responde «revocada» durante una renovación, la autorización local se aparta y
  el acceso termina **al cerrar MultiCast**: nunca se corta una emisión o grabación en curso.
- Si el equipo no se vuelve a conectar, el acceso dura hasta `exp`, como máximo 30 días desde
  la última renovación.

Para revocaciones más rápidas se puede bajar `licenseDays` (p. ej. 7) en la Edge Function, a
costa de exigir conexión más a menudo.

## Actualizaciones

- La comprobación, descarga e instalación de actualizaciones firmadas funcionan también en la
  pantalla de activación: un fallo de Supabase no impide instalar correcciones.
- La activación está en la carpeta de datos y no se pierde al actualizar.
- Si una versión futura cambia el formato (`v`), el cliente lo mostrará como autorización no
  válida y pedirá renovarla.

## Administración

Ver INVITE_MANAGEMENT.md.
- `multicast-beta-admin` exige un **JWT de Supabase Auth**, validado en el código contra Auth, y que el usuario esté
  en `multicast_beta_admins`; nunca usa ni expone claves secretas en el cliente.
- Alternativa sin herramientas: el editor SQL del panel de Supabase, que ya exige iniciar sesión
  como dueño del proyecto.

No existe un panel administrativo de TecniStudio. El administrador es tu usuario existente de
TecniLauncher (su UUID en `multicast.multicast_beta_admins`).

## Configuración de Supabase y despliegue

Proyecto **compartido con TecniLauncher**, aislado por esquema (`multicast`), rol
(`multicast_beta_api`) y nombres.
- Compatibilidad, riesgos, copia de seguridad, migración, reversión y autorizaciones:
  **SHARED_PROJECT.md**. Claves Ed25519: **SUPABASE_DEPLOY.md**.
- **Con `endpoint` vacío en `assets/beta_access.json`, el sistema está desactivado en esa
  compilación.** Así está hoy.

## Recuperación ante pérdida de claves

| Pérdida o filtración | Consecuencia | Qué hacer |
|---|---|---|
| Clave privada de autorizaciones **perdida** | No se pueden emitir ni renovar autorizaciones con la clave actual | Generar un par nuevo, publicar una versión con la nueva clave pública y fijar los secretos. Las instalaciones antiguas siguen hasta caducar (≤ 30 días); después actualizan y renuevan con su código |
| Clave privada **filtrada** | Alguien podría firmar autorizaciones válidas para esa versión | Igual que arriba, cuanto antes. Las autorizaciones falsas dejan de valer en versiones con la clave nueva |
| Clave secreta del proyecto filtrada | Acceso total al proyecto (TecniLauncher y MultiCast) | Rotar las claves en el panel de Supabase |
| Contraseña de `multicast_beta_api` filtrada | Solo llamar a las funciones de MultiCast | `alter role multicast_beta_api password '…'` y actualizar `MCS_DB_URL` |
| Contraseña de administrador | Gestión de invitaciones | Cambiarla en Auth; quitar su fila de `multicast_beta_admins` |

Guardar las claves privadas con copia de seguridad cifrada, separadas de la de actualizaciones.

## Riesgos conocidos

- **Control de acceso, no protección anticopia**: el código es MIT y se publicará. Quien
  recompile puede quitar la comprobación. El sistema sirve para gestionar quién recibe la beta
  y soporte, no para impedir el uso de un software libre.
- Revocación no inmediata sin conexión (diseño).
- Atrasar el reloj de Windows no alarga la validez más allá de `exp`, pero permite usar una
  autorización ya caducada si se atrasa la fecha. Riesgo aceptado para la beta.
- Concurrencia verificada en PostgreSQL 17 real con 40 conexiones simultáneas (pg_real.test.mjs).
  Repetida a través del rol dedicado y con un esquema simulado de TecniLauncher (SHARED_PROJECT.md §6).
- La IP para los límites viene de `x-forwarded-for` (la pone la pasarela de Supabase).
