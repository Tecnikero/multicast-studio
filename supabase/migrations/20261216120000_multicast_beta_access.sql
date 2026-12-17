-- MultiCast Studio: acceso a la beta por invitación.
--
-- Pensada para convivir en un proyecto Supabase COMPARTIDO (el de TecniLauncher) sin tocar nada
-- ajeno (ver docs/beta/SHARED_PROJECT.md y ACCESS_SYSTEM.md):
-- * Todo vive en el esquema propio `multicast`: fuera de `public` (la API REST no lo expone) y
--   fuera de los privilegios por defecto que Supabase define para `public`.
-- * Rol propio `multicast_beta_api` (creado sin LOGIN; la contraseña la pone el responsable):
--   solo USAGE en el esquema y EXECUTE en las funciones de la API. Sin acceso a ninguna tabla,
--   ni de MultiCast ni de TecniLauncher. Las Edge Functions se conectan con él, no con service_role.
-- * RLS activado y forzado SIN políticas; sin privilegios para public/anon/authenticated.
-- * Los códigos no se guardan: solo SHA-256 de su forma normalizada. Son de 125 bits
--   aleatorios (25 caracteres Crockford base32), así que un hash rápido sin sal es suficiente:
--   no hay diccionario que probar y 2^125 intentos es inalcanzable (a diferencia de contraseñas).
-- * La activación es atómica: la fila de la invitación se bloquea (FOR UPDATE) y el contador
--   se actualiza en la misma transacción; dos activaciones simultáneas no pueden superar el
--   límite. Reintentar desde la misma instalación devuelve la activación existente.
-- * Solo CREA objetos propios: no altera ni borra nada existente. Reversión:
--   supabase/rollback/20261216120000_multicast_beta_access.down.sql

create extension if not exists pgcrypto with schema extensions;  -- ya existe en Supabase: no hace nada

create schema if not exists multicast;
comment on schema multicast is 'MultiCast Studio (beta por invitación). Independiente de TecniLauncher.';
revoke all on schema multicast from public, anon, authenticated, service_role;

do $$
begin
    if not exists (select 1 from pg_roles where rolname = 'multicast_beta_api') then
        create role multicast_beta_api nologin noinherit nocreatedb nocreaterole;
    end if;
end $$;
comment on role multicast_beta_api is 'MultiCast Studio: Edge Functions de la beta. Solo EXECUTE en multicast.*';
grant usage on schema multicast to multicast_beta_api;

-- ---------------------------------------------------------------- tablas
create table if not exists multicast.multicast_beta_invites (
    id uuid primary key default gen_random_uuid(),
    code_hash text not null unique check (code_hash ~ '^[0-9a-f]{64}$'),
    status text not null default 'active' check (status in ('active', 'revoked')),
    max_activations integer not null default 1 check (max_activations between 1 and 1000),
    activation_count integer not null default 0 check (activation_count >= 0),
    created_at timestamptz not null default now(),
    expires_at timestamptz,
    revoked_at timestamptz,
    created_by text,
    label text check (char_length(label) <= 200),
    constraint activation_count_le_max check (activation_count <= max_activations)
);
comment on table multicast.multicast_beta_invites is
    'MultiCast Studio beta: invitaciones. Solo hash del código. Acceso exclusivo vía funciones (rol multicast_beta_api).';
comment on column multicast.multicast_beta_invites.expires_at is
    'Fecha límite para CANJEAR el código. Las activaciones ya hechas siguen hasta que se revoquen.';

create table if not exists multicast.multicast_beta_activations (
    id uuid primary key default gen_random_uuid(),
    invite_id uuid not null references multicast.multicast_beta_invites (id) on delete restrict,
    installation_id_hash text not null check (installation_id_hash ~ '^[0-9a-f]{64}$'),
    client_version text check (char_length(client_version) <= 40),
    activated_at timestamptz not null default now(),
    revoked_at timestamptz,
    last_validation_at timestamptz,
    unique (invite_id, installation_id_hash)
);
comment on table multicast.multicast_beta_activations is
    'MultiCast Studio beta: instalaciones activadas (identificador aleatorio de instalación, hasheado; sin datos personales).';
create index if not exists multicast_beta_activations_install_idx
    on multicast.multicast_beta_activations (installation_id_hash) where revoked_at is null;
create index if not exists multicast_beta_activations_invite_idx
    on multicast.multicast_beta_activations (invite_id);

-- límites de solicitudes (ventana fija por clave: hash de IP o de instalación)
create table if not exists multicast.multicast_beta_rate (
    key text primary key,
    window_start timestamptz not null,
    hits integer not null
);

-- administradores (usuarios de Supabase Auth autorizados a gestionar invitaciones)
create table if not exists multicast.multicast_beta_admins (
    user_id uuid primary key,
    note text,
    created_at timestamptz not null default now()
);
comment on table multicast.multicast_beta_admins is
    'Usuarios de Supabase Auth que pueden usar multicast-beta-admin. Se añaden a mano desde el panel SQL.';

alter table multicast.multicast_beta_invites enable row level security;
alter table multicast.multicast_beta_activations enable row level security;
alter table multicast.multicast_beta_rate enable row level security;
alter table multicast.multicast_beta_admins enable row level security;
alter table multicast.multicast_beta_invites force row level security;
alter table multicast.multicast_beta_activations force row level security;
alter table multicast.multicast_beta_rate force row level security;
alter table multicast.multicast_beta_admins force row level security;
revoke all on multicast.multicast_beta_invites, multicast.multicast_beta_activations,
    multicast.multicast_beta_rate, multicast.multicast_beta_admins from public, anon, authenticated, service_role, multicast_beta_api;

-- ---------------------------------------------------------------- utilidades
-- Forma normalizada: mayúsculas, solo [0-9A-Z], sin prefijo MCS, O→0, I/L→1 (Crockford).
create or replace function multicast.multicast_beta_normalize(p_code text)
returns text language sql immutable set search_path = '' as $$
    select translate(
        regexp_replace(regexp_replace(upper(coalesce(p_code, '')), '[^0-9A-Z]', '', 'g'), '^MCS', ''),
        'OIL', '011')
$$;

create or replace function multicast.multicast_beta_code_hash(p_code text)
returns text language sql immutable set search_path = '' as $$
    select encode(sha256(convert_to('multicast-beta-v1:' || multicast.multicast_beta_normalize(p_code), 'UTF8')), 'hex')
$$;

-- true = se permite; false = se superó el límite en la ventana
create or replace function multicast.multicast_beta_rate_hit(p_key text, p_max integer, p_window_secs integer)
returns boolean language plpgsql security definer set search_path = '' as $$
declare
    v_hits integer;
begin
    insert into multicast.multicast_beta_rate as r (key, window_start, hits)
    values (p_key, now(), 1)
    on conflict (key) do update
        set hits = case when r.window_start < now() - make_interval(secs => p_window_secs) then 1 else r.hits + 1 end,
            window_start = case when r.window_start < now() - make_interval(secs => p_window_secs) then now() else r.window_start end
    returning hits into v_hits;
    -- limpieza ocasional de ventanas viejas
    if random() < 0.02 then
        delete from multicast.multicast_beta_rate where window_start < now() - interval '1 day';
    end if;
    return v_hits <= p_max;
end $$;

-- ---------------------------------------------------------------- cliente (vía Edge Function)
-- Resultado: {status: ok|invalid|expired|full, activation_id, reused}
create or replace function multicast.multicast_beta_activate(p_code text, p_installation_hash text, p_client_version text default null)
returns jsonb language plpgsql security definer set search_path = '' as $$
declare
    v_inv multicast.multicast_beta_invites%rowtype;
    v_act multicast.multicast_beta_activations%rowtype;
begin
    if p_installation_hash is null or p_installation_hash !~ '^[0-9a-f]{64}$' then
        return jsonb_build_object('status', 'invalid');
    end if;
    -- la instalación ya tiene una activación vigente (con este u otro código): se reutiliza
    select a.* into v_act
      from multicast.multicast_beta_activations a
      join multicast.multicast_beta_invites i on i.id = a.invite_id
     where a.installation_id_hash = p_installation_hash and a.revoked_at is null and i.status = 'active'
     order by a.activated_at
     limit 1;
    if found then
        update multicast.multicast_beta_activations set last_validation_at = now(), client_version = left(p_client_version, 40)
         where id = v_act.id;
        return jsonb_build_object('status', 'ok', 'activation_id', v_act.id, 'reused', true);
    end if;

    -- bloquea la invitación: las activaciones simultáneas del mismo código van en fila
    select * into v_inv from multicast.multicast_beta_invites
     where code_hash = multicast.multicast_beta_code_hash(p_code)
     for update;
    if not found or v_inv.status <> 'active' then
        return jsonb_build_object('status', 'invalid'); -- revocada o inexistente: misma respuesta
    end if;
    if v_inv.expires_at is not null and v_inv.expires_at <= now() then
        return jsonb_build_object('status', 'expired');
    end if;

    -- misma instalación y mismo código tras esperar el bloqueo (dos peticiones simultáneas):
    -- vigente → se reutiliza; revocada → no se reactiva sola
    select * into v_act from multicast.multicast_beta_activations
     where invite_id = v_inv.id and installation_id_hash = p_installation_hash;
    if found then
        if v_act.revoked_at is null then
            return jsonb_build_object('status', 'ok', 'activation_id', v_act.id, 'reused', true);
        end if;
        return jsonb_build_object('status', 'invalid');
    end if;
    if v_inv.activation_count >= v_inv.max_activations then
        return jsonb_build_object('status', 'full');
    end if;

    insert into multicast.multicast_beta_activations (invite_id, installation_id_hash, client_version, last_validation_at)
    values (v_inv.id, p_installation_hash, left(p_client_version, 40), now())
    returning * into v_act;
    update multicast.multicast_beta_invites set activation_count = activation_count + 1 where id = v_inv.id;
    return jsonb_build_object('status', 'ok', 'activation_id', v_act.id, 'reused', false);
end $$;

-- Renovación periódica de la autorización. {status: ok|revoked}
create or replace function multicast.multicast_beta_renew(p_activation_id uuid, p_installation_hash text, p_client_version text default null)
returns jsonb language plpgsql security definer set search_path = '' as $$
declare
    v_ok boolean;
begin
    update multicast.multicast_beta_activations a
       set last_validation_at = now(), client_version = coalesce(left(p_client_version, 40), a.client_version)
      from multicast.multicast_beta_invites i
     where a.id = p_activation_id
       and a.installation_id_hash = p_installation_hash
       and a.revoked_at is null
       and i.id = a.invite_id
       and i.status = 'active'
    returning true into v_ok;
    return jsonb_build_object('status', case when v_ok then 'ok' else 'revoked' end);
end $$;

-- ---------------------------------------------------------------- administración
create or replace function multicast.multicast_beta_is_admin(p_user_id uuid)
returns boolean language sql stable security definer set search_path = '' as $$
    select exists (select 1 from multicast.multicast_beta_admins where user_id = p_user_id)
$$;

-- Crea una invitación con un código aleatorio de 125 bits. El código en claro solo se devuelve aquí.
create or replace function multicast.multicast_beta_create_invite(
    p_label text default null, p_max_activations integer default 1,
    p_expires_at timestamptz default null, p_created_by text default null)
returns jsonb language plpgsql security definer set search_path = '' as $$
declare
    v_alpha constant text := '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
    v_bytes bytea := extensions.gen_random_bytes(25);
    v_raw text := '';
    v_code text;
    v_id uuid;
begin
    -- 25 bytes → 25 símbolos de 5 bits (byte % 32: 256 es múltiplo de 32, sin sesgo)
    for i in 0..24 loop
        v_raw := v_raw || substr(v_alpha, (get_byte(v_bytes, i) % 32) + 1, 1);
    end loop;
    v_code := 'MCS-' || substr(v_raw, 1, 5) || '-' || substr(v_raw, 6, 5) || '-' || substr(v_raw, 11, 5)
              || '-' || substr(v_raw, 16, 5) || '-' || substr(v_raw, 21, 5);
    insert into multicast.multicast_beta_invites (code_hash, max_activations, expires_at, created_by, label)
    values (multicast.multicast_beta_code_hash(v_code), p_max_activations, p_expires_at, left(p_created_by, 100), p_label)
    returning id into v_id;
    return jsonb_build_object('id', v_id, 'code', v_code, 'max_activations', p_max_activations, 'expires_at', p_expires_at);
end $$;

create or replace function multicast.multicast_beta_list_invites()
returns jsonb language sql stable security definer set search_path = '' as $$
    select coalesce(jsonb_agg(jsonb_build_object(
        'id', i.id, 'label', i.label, 'status',
        case when i.status = 'revoked' then 'revoked'
             when i.expires_at is not null and i.expires_at <= now() then 'expired'
             else 'active' end,
        'max_activations', i.max_activations, 'activation_count', i.activation_count,
        'active_installations', (select count(*) from multicast.multicast_beta_activations a where a.invite_id = i.id and a.revoked_at is null),
        'created_at', i.created_at, 'expires_at', i.expires_at, 'revoked_at', i.revoked_at, 'created_by', i.created_by
    ) order by i.created_at desc), '[]'::jsonb)
    from multicast.multicast_beta_invites i
$$;

create or replace function multicast.multicast_beta_list_activations(p_invite_id uuid default null)
returns jsonb language sql stable security definer set search_path = '' as $$
    select coalesce(jsonb_agg(jsonb_build_object(
        'id', a.id, 'invite_id', a.invite_id, 'invite_label', i.label,
        'installation', left(a.installation_id_hash, 12), 'client_version', a.client_version,
        'activated_at', a.activated_at, 'last_validation_at', a.last_validation_at, 'revoked_at', a.revoked_at
    ) order by a.activated_at desc), '[]'::jsonb)
    from multicast.multicast_beta_activations a join multicast.multicast_beta_invites i on i.id = a.invite_id
    where p_invite_id is null or a.invite_id = p_invite_id
$$;

-- Revocar una invitación: no se puede canjear más y sus activaciones dejan de renovarse.
create or replace function multicast.multicast_beta_revoke_invite(p_invite_id uuid)
returns boolean language sql security definer set search_path = '' as $$
    with u as (
        update multicast.multicast_beta_invites set status = 'revoked', revoked_at = coalesce(revoked_at, now())
         where id = p_invite_id returning 1)
    select exists (select 1 from u)
$$;

-- Revocar una instalación concreta (deja de renovarse; libera la plaza si p_free_slot).
create or replace function multicast.multicast_beta_revoke_activation(p_activation_id uuid, p_free_slot boolean default false)
returns boolean language plpgsql security definer set search_path = '' as $$
declare
    v_invite uuid;
begin
    update multicast.multicast_beta_activations set revoked_at = now()
     where id = p_activation_id and revoked_at is null
    returning invite_id into v_invite;
    if v_invite is null then
        return false;
    end if;
    if p_free_slot then
        update multicast.multicast_beta_invites set activation_count = greatest(activation_count - 1, 0) where id = v_invite;
    end if;
    return true;
end $$;

-- Ampliar plazas de una invitación existente.
create or replace function multicast.multicast_beta_set_max(p_invite_id uuid, p_max integer)
returns boolean language sql security definer set search_path = '' as $$
    with u as (
        update multicast.multicast_beta_invites set max_activations = p_max
         where id = p_invite_id and p_max >= activation_count returning 1)
    select exists (select 1 from u)
$$;

-- Nadie más que el rol multicast_beta_api (Edge Functions) puede ejecutar estas funciones; el
-- responsable las usa desde el editor SQL como propietario (postgres).
do $$
declare
    f text;
begin
    foreach f in array array[
        'multicast_beta_rate_hit(text,integer,integer)',
        'multicast_beta_activate(text,text,text)',
        'multicast_beta_renew(uuid,text,text)',
        'multicast_beta_is_admin(uuid)',
        'multicast_beta_create_invite(text,integer,timestamptz,text)',
        'multicast_beta_list_invites()',
        'multicast_beta_list_activations(uuid)',
        'multicast_beta_revoke_invite(uuid)',
        'multicast_beta_revoke_activation(uuid,boolean)',
        'multicast_beta_set_max(uuid,integer)',
        'multicast_beta_normalize(text)',
        'multicast_beta_code_hash(text)'
    ] loop
        execute format('revoke all on function multicast.%s from public, anon, authenticated, service_role', f);
    end loop;
    -- solo lo que llaman las Edge Functions (normalize/code_hash son internas)
    foreach f in array array[
        'multicast_beta_rate_hit(text,integer,integer)',
        'multicast_beta_activate(text,text,text)',
        'multicast_beta_renew(uuid,text,text)',
        'multicast_beta_is_admin(uuid)',
        'multicast_beta_create_invite(text,integer,timestamptz,text)',
        'multicast_beta_list_invites()',
        'multicast_beta_list_activations(uuid)',
        'multicast_beta_revoke_invite(uuid)',
        'multicast_beta_revoke_activation(uuid,boolean)',
        'multicast_beta_set_max(uuid,integer)'
    ] loop
        execute format('grant execute on function multicast.%s to multicast_beta_api', f);
    end loop;
end $$;
