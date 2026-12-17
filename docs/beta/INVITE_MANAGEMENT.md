# Gestión de invitaciones

Requisitos:
- sistema desplegado (ACCESS_SYSTEM.md → Despliegue),
- tu usuario en `multicast_beta_admins`,
- Node 18+.

```powershell
$env:MCS_SUPABASE_URL = "https://<ref>.supabase.co"
$env:MCS_SUPABASE_PUBLISHABLE_KEY = "<sb_publishable_…>"   # pública: no da acceso a las tablas
$env:MCS_ADMIN_EMAIL = "<tu correo de administrador>"
```

La contraseña se pide por teclado y no se guarda.

## Generar invitaciones

```powershell
node tools/beta-admin.mjs create --label "Tester: Ana" --max 1 --expires 2027-03-31
node tools/beta-admin.mjs create --label "Lote enero" --max 1 --count 5
```

- `--max`: cuántas instalaciones pueden usar el código (1 = un equipo; 2 = por ejemplo PC y
  portátil).
- `--expires`: fecha límite para **canjearlo**. Quien ya activó sigue hasta que lo revoques.
- **El código solo se ve en ese momento.** Si se pierde, revócalo y crea otro.

## Entregar los códigos

- Por un canal privado (mensaje directo), uno por persona; nunca en público.
- Junto con el instalador (o el enlace) y estas instrucciones:
  1. Instalar.
  2. Abrir MultiCast.
  3. Pegar el código.
  4. «Activar beta».
- Mayúsculas, espacios y guiones dan igual.

## Consultar

```powershell
node tools/beta-admin.mjs list                   # estado, plazas usadas, instalaciones activas
node tools/beta-admin.mjs activations            # todas las instalaciones
node tools/beta-admin.mjs activations <invite_id>
```

Las instalaciones se muestran por un prefijo de su hash. No hay datos personales que mostrar.

## Revocar

```powershell
node tools/beta-admin.mjs revoke <invite_id>                       # el código deja de valer y sus instalaciones dejan de renovarse
node tools/beta-admin.mjs revoke-activation <activation_id>        # solo una instalación
node tools/beta-admin.mjs revoke-activation <activation_id> --free # y libera su plaza (p. ej. reinstaló Windows)
```

Efecto: en la siguiente renovación (al abrir MultiCast con conexión), o como mucho cuando caduque
la autorización (30 días). Ver ACCESS_SYSTEM.md → Revocación.

## Ampliar la beta

- Más testers: `create --count N`.
- Más plazas para un código existente: `node tools/beta-admin.mjs set-max <invite_id> <n>`.
- Para cientos de usuarios el esquema ya sirve; convendría añadir un panel web autenticado
  sobre la misma API y exportar a CSV.

## Sin herramientas (editor SQL del panel de Supabase)

```sql
select multicast.multicast_beta_create_invite('Tester: Ana', 1, '2027-03-31', 'panel');
select multicast.multicast_beta_list_invites();
select multicast.multicast_beta_list_activations(null);
select multicast.multicast_beta_revoke_invite('<invite_id>');
select multicast.multicast_beta_revoke_activation('<activation_id>', true);
select multicast.multicast_beta_set_max('<invite_id>', 3);
```

## Pruebas (sin tocar invitaciones reales)

```powershell
cd supabase/tests; npm install; npm test     # migración + funciones: Postgres embebido y PostgreSQL 17 real
node supabase/tests/e2e_server.mjs "$env:TEMP\e2e.json"   # servidor local para probar la app
```
