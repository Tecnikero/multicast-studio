# Despliegue en Supabase: proyecto exclusivo de MultiCast Studio

Estado: **preparado y probado en local; nada desplegado**. Decisión tomada: proyecto nuevo y
propio. **No se reutiliza TecniLauncher**, que tiene usuarios reales.

## 1. Plan gratuito: ¿cuesta algo?

Comprobado el 16/12/2026:
- en la cuenta, con las herramientas de Supabase en modo lectura;
- en la página oficial de precios.

| | |
|---|---|
| Plan de la organización | **Free** |
| Proyectos activos | **1 de 2** (TecniLauncher) → cabe uno más **sin coste** |
| Base de datos | 500 MB por proyecto (este sistema usa kilobytes) |
| Edge Functions | 500 000 invocaciones/mes (una activación o renovación = 1) |
| Auth | 50 000 usuarios activos/mes (solo habrá 1: el administrador) |
| Salida de datos | 5 GB/mes (cada respuesta ocupa < 1 KB) |
| Copias de seguridad | **no incluidas** en Free |
| Pausa | **tras 1 semana de poca actividad** |

En Free no hay cargos por exceso: se avisa y se restringe. Crear el proyecto no pide tarjeta
mientras la organización siga en Free.

Consecuencias y cómo las cubrimos:
- **Pausa por inactividad**:
  - las apps ya activadas siguen funcionando sin conexión;
  - las activaciones nuevas y las renovaciones fallarían con «servicio no disponible» hasta
    reanudarlo desde el panel (un clic).
  - Mientras haya testers, sus renovaciones generan actividad. Supabase avisa por correo una
    semana antes.
  - Si se pausa, el periodo de gracia de 30 días da margen de sobra.
- **Sin copias automáticas**: los datos son pocos y regenerables. Haz una copia manual tras
  cambios importantes: `supabase db dump --data-only -f copia.sql` (contiene hashes, no códigos).
  **Lo que no se puede perder son las claves Ed25519**: ver la sección 4.
- **Tercer proyecto**: con 2 activos, otro proyecto exigiría pausar uno o pasar a Pro (25 $/mes).

## 2. Independencia de TecniLauncher (verificado)

- La migración solo crea objetos `multicast_beta_*` y usa `pgcrypto`.
- No hay claves foráneas a `auth.users` ni referencias a tablas, esquemas o buckets ajenos.
- Las funciones solo usan variables que Supabase inyecta en cualquier proyecto, más los dos
  secretos propios.
- No hay URL ni identificadores de proyecto en el código.
- `tools/deploy-beta.ps1` se niega a desplegar en un proyecto cuyo nombre no contenga
  «MultiCast».

**Claves de API nuevas**: los proyectos nuevos usan `sb_publishable_…` y `sb_secret_…`. Las
heredadas (`anon` / `service_role`) dejan de funcionar a finales de 2026. Ya está adaptado:
- Las funciones leen `SUPABASE_SECRET_KEYS` y `SUPABASE_PUBLISHABLE_KEYS`, con las heredadas
  como respaldo.
- Envían las claves nuevas solo en la cabecera `apikey`, nunca como `Bearer`.
- Las dos funciones van con `verify_jwt = false`, como indica Supabase para las claves nuevas:
  - la de administración valida el JWT del usuario en el código, contra Auth, y comprueba la
    lista de administradores;
  - la de activación es pública por diseño.

## 3. Seguridad revisada (contra PostgreSQL 17 real)

`cd supabase/tests; npm test` ejecuta 24 pruebas:
- 16 en Postgres embebido;
- 8 en un **PostgreSQL 17.12 real y desechable**, con 40 conexiones simultáneas.

| Comprobación | Resultado |
|---|---|
| 60 instalaciones a la vez contra 5 plazas | 5 activadas, 55 «sin plazas», contador = filas |
| La misma instalación 25 veces a la vez | 1 plaza, la misma activación para todas |
| 10 rondas de reintentos + instalaciones nuevas mezclados | siempre exactamente el límite |
| Revocar mientras se activa | sin estados incoherentes; después, rechazado |
| Forzar el contador por encima del límite | lo impide el `CHECK` de la base de datos |
| `anon` / `authenticated` | sin acceso a las 4 tablas ni a las funciones, **incluso con los privilegios por defecto de Supabase** (emulados en la prueba) |
| RLS | activado y forzado en las 4 tablas, sin políticas |
| Funciones | `search_path` vacío; las que tocan tablas, `security definer`; ninguna ejecutable por la API pública |
| Contenido | solo hashes SHA-256 de los códigos |

Otros puntos revisados:
- **IP para los límites**: se usa la primera de `x-forwarded-for`. Falsearla solo esquiva el
  límite por IP (sigue el de 12/h por instalación) y la fuerza bruta sigue siendo inviable
  (125 bits).
- **Registros**: las funciones no registran códigos, identificadores ni autorizaciones.
- **Auth**: registro de usuarios **desactivado**. El único usuario es el administrador.

Repetir contra el proyecto nuevo **antes de abrir la beta** (requiere tu autorización y la cadena
de conexión, que no se guarda):

```powershell
cd supabase/tests
$env:MCS_PG_URL = "<cadena de conexión del proyecto MultiCast (Settings → Database)>"
npm run test:pg
Remove-Item Env:MCS_PG_URL
```

Esto crea invitaciones de prueba con etiqueta `pgtest-` y las borra al terminar. Hazlo solo
antes de que haya testers.

## 4. Claves Ed25519 de producción: generar y respaldar

Las claves de **autorizaciones** son distintas de las de **actualizaciones**. Nunca van en el
repositorio ni en `dist\`.

```powershell
# 1. Generar (fuera del repositorio; la herramienta se niega a sobrescribir)
node tools/beta-keys.mjs generar "$env:USERPROFILE\MultiCastStudio-licencias"
# 2. Copia cifrada (contraseña ≥ 14 caracteres; scrypt + AES-256-GCM)
node tools/beta-keys.mjs respaldar "$env:USERPROFILE\MultiCastStudio-licencias" "E:\copia-claves-beta.json"
# 3. Comprobar que la copia se descifra y coincide
node tools/beta-keys.mjs verificar "E:\copia-claves-beta.json" "$env:USERPROFILE\MultiCastStudio-licencias"
```

Dónde guardar cada cosa:
- **Archivo cifrado**: en al menos **dos sitios** separados del PC (USB y nube personal).
- **Contraseña**: en tu gestor de contraseñas, nunca junto al archivo.
- **Huella** (`node tools/beta-keys.mjs huella <carpeta>`): anótala en el gestor junto a la
  contraseña. Identifica la clave sin revelarla.
- **Recuperar**: `node tools/beta-keys.mjs restaurar <copia> <carpeta nueva>`.
- La clave privada queda con permisos solo para tu usuario de Windows.
- **Si se pierde o filtra**: ver ACCESS_SYSTEM.md → Recuperación ante pérdida de claves.

## 5. Procedimiento de despliegue (lo ejecutas tú)

Requisitos:
- Supabase CLI: `npm i -g supabase` o `npx supabase@2`, que el script usa solo si hace falta.
- `supabase login`.

1. **Crear el proyecto** en el panel:
   - organización actual;
   - nombre **MultiCast Studio**;
   - región `South America (São Paulo)`, la misma que TecniLauncher y cercana a ti;
   - contraseña de base de datos fuerte, guardada en el gestor.
   - Anota el **ref** (20 caracteres, Settings → General).
2. **Claves**: la sección 4, completa (con la copia verificada).
3. **Vista previa** (no cambia nada):
   `.\tools\deploy-beta.ps1 -ProjectRef <ref> -ClavesDir "$env:USERPROFILE\MultiCastStudio-licencias"`
4. **Desplegar**: el mismo comando con `-Ejecutar`. El script:
   - comprueba el nombre del proyecto y las claves;
   - enlaza el proyecto y muestra la migración;
   - pide escribir `APLICAR` y la aplica;
   - fija los secretos desde un archivo temporal que borra al terminar;
   - despliega las dos funciones.
5. **Auth** (panel → Authentication):
   - Sign In / Providers → desactivar **Allow new users to sign up**.
   - Users → **Add user** → *Create new user*:
     - tu correo de administrador y una contraseña fuerte;
     - marcar **Auto Confirm User**.
   - Copia su **UUID**.
6. **Administrador** (panel → SQL Editor):
   ```sql
   insert into public.multicast_beta_admins (user_id, note) values ('<UUID>', 'administrador principal');
   ```
7. **Comprobación** (no modifica datos):
   ```powershell
   $env:MCS_SUPABASE_URL = "https://<ref>.supabase.co"
   $env:MCS_SUPABASE_PUBLISHABLE_KEY = "<sb_publishable_… de Settings → API Keys>"
   node tools/smoke-test-beta.mjs
   ```
8. **Invitación de prueba y prueba completa**:
   ```powershell
   $env:MCS_ADMIN_EMAIL = "<tu correo de administrador>"
   node tools/beta-admin.mjs create --label "prueba despliegue" --max 1
   $env:MCS_SMOKE_CODE = "<código mostrado>"; node tools/smoke-test-beta.mjs
   node tools/beta-admin.mjs revoke <id de esa invitación>
   ```
9. **App**:
   - `node tools/beta-keys.mjs configurar-app "$env:USERPROFILE\MultiCastStudio-licencias" <ref>`;
   - recompilar la release;
   - probar en una máquina limpia (RELEASE_CHECKLIST → Acceso por invitación).
   - `assets/beta_access.json` solo lleva la URL y la clave **pública**: se puede subir al
     repositorio.

## 6. Qué requiere tu autorización, y qué necesito

| Acción | Quién | Autorización |
|---|---|---|
| Crear el proyecto «MultiCast Studio» (Free, 0 $) | tú en el panel, o yo con la herramienta de Supabase si me lo pides | **sí** |
| Generar las claves de producción y su copia cifrada | tú (la contraseña de la copia es tuya) | **sí** |
| Aplicar la migración y desplegar las 2 funciones | `deploy-beta.ps1 -Ejecutar` | **sí** |
| Fijar los secretos | el mismo script | **sí** |
| Desactivar el registro y crear el usuario administrador | tú en el panel (la contraseña no debe pasar por mí) | **sí** |
| Ejecutar las pruebas contra la base del proyecto (`MCS_PG_URL`) | tú o yo con la cadena que me des | **sí** |
| Rellenar `assets/beta_access.json`, recompilar y hacer commit | yo, en local | sí (incluye el endpoint real) |
| Push y publicar instaladores | — | **sí**, más adelante |

Para el primer administrador:
- No necesito tu contraseña, y no debe pasar por mí.
- Si quieres que prepare el `insert`, necesito solo el **UUID** del usuario. El correo no hace
  falta: lo escribes tú en el panel y en `MCS_ADMIN_EMAIL` cuando uses la herramienta.
- Del proyecto necesito el **ref** y, para la comprobación, la clave **publishable**. Las dos son
  públicas.
- **Nunca** me pases la clave `sb_secret_…`, la contraseña de la base de datos ni la clave
  privada.
