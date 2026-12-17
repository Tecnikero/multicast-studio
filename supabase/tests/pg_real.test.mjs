// Pruebas contra un PostgreSQL 17 REAL, local y desechable (binarios oficiales del paquete
// embedded-postgres). Nunca usa la base de producción.
//
// Simula el proyecto compartido: lo que trae Supabase (roles de la API, privilegios por defecto en
// public, extensions, auth, historial de migraciones) más un esquema parecido al de TecniLauncher
// (tablas con RLS y políticas, funciones definer concedidas a anon, trigger, datos). Después:
//   1. aplica la migración con tools/apply-migration.mjs (modo prueba y modo aplicar) y comprueba
//      que la huella de todo lo ajeno y los datos de TecniLauncher no cambian;
//   2. prueba la activación con conexiones simultáneas de verdad usando el rol dedicado
//      multicast_beta_api (igual que las Edge Functions);
//   3. comprueba que ese rol no puede leer ni ejecutar nada de TecniLauncher ni las tablas propias;
//   4. revierte con el script de reversión y vuelve a comprobar la huella y los datos.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, existsSync, cpSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomBytes, generateKeyPairSync } from "node:crypto";
import pg from "pg";
import { ed25519Signer, handleActivate, sqlRpc } from "../functions/_shared/multicast_beta.ts";
import { run, files } from "../../tools/apply-migration.mjs";

let server, dir, admin, api, deps, baseUrl, baseline, baselineData;
const f = files();
const quiet = () => {};

// esquema parecido al de TecniLauncher (nombres genéricos; sin datos reales)
const TECNILAUNCHER_SIM = `
create schema auth;
create table auth.users (id uuid primary key default gen_random_uuid(), email text, created_at timestamptz default now());
create schema supabase_migrations;
create table supabase_migrations.schema_migrations (version text primary key, statements text[], name text);
insert into supabase_migrations.schema_migrations (version, name) values
  ('20261128051600', 'amigos_v1'), ('20261201000000', 'chat_v1'), ('20261212171812', 'firma_y_pases');
create extension pgcrypto with schema extensions;

create table public.perfiles (id uuid primary key references auth.users (id), nombre text not null, creado timestamptz default now());
alter table public.perfiles enable row level security;
create policy perfiles_leer on public.perfiles for select to anon, authenticated using (true);
create policy perfiles_editar on public.perfiles for update to authenticated using (nombre is not null);
create table public.amigos (id bigserial primary key, de uuid not null, para uuid not null, estado text default 'pendiente');
alter table public.amigos enable row level security;
create table public.catalogo_skins (id bigserial primary key, nombre text, likes int default 0);
alter table public.catalogo_skins enable row level security;
create policy catalogo_leer on public.catalogo_skins for select using (true);
create function public.contar_editor() returns int language sql security definer set search_path = '' as $$ select count(*)::int from public.perfiles $$;
create function public.amigos_overview(p_me uuid) returns jsonb language sql security definer set search_path = '' as
  $$ select jsonb_build_object('n', count(*)) from public.amigos where de = p_me or para = p_me $$;
revoke execute on function public.amigos_overview(uuid) from anon;
-- como en TecniLauncher: ninguna función de public es ejecutable por PUBLIC (solo por roles concretos)
revoke execute on function public.contar_editor(), public.amigos_overview(uuid) from public;
create function public.tocar_perfil() returns trigger language plpgsql as $$ begin new.creado := now(); return new; end $$;
revoke execute on function public.tocar_perfil() from public;
create trigger perfiles_tocar before update on public.perfiles for each row execute function public.tocar_perfil();
insert into auth.users (email) select 'usuario' || g || '@ejemplo.invalid' from generate_series(1, 6) g;
insert into public.perfiles (id, nombre) select id, 'jugador-' || row_number() over () from auth.users;
insert into public.amigos (de, para) select a.id, b.id from auth.users a, auth.users b where a.id < b.id limit 5;
insert into public.catalogo_skins (nombre) values ('a'), ('b'), ('c');
`;

const dataHash = async () => (await admin.query(`select md5(
  (select coalesce(string_agg(t::text, ',' order by t::text), '') from auth.users t) ||
  (select coalesce(string_agg(t::text, ',' order by t::text), '') from public.perfiles t) ||
  (select coalesce(string_agg(t::text, ',' order by t::text), '') from public.amigos t) ||
  (select coalesce(string_agg(t::text, ',' order by t::text), '') from public.catalogo_skins t) ||
  (select string_agg(version, ',' order by version) from supabase_migrations.schema_migrations where version <> '20261216120000')) h`)).rows[0].h;
const fingerprint = async () => Object.fromEntries((await admin.query(f.fingerprint)).rows.map((r) => [r.categoria, `${r.elementos}:${r.huella}`]));

before(async () => {
  // binarios oficiales de PostgreSQL 17, copiados a una ruta corta (Windows no lanza ejecutables
  // con rutas de más de 260 caracteres)
  const src = fileURLToPath(new URL("node_modules/@embedded-postgres/windows-x64/native/", import.meta.url));
  const bin = join(tmpdir(), "mcs-pg17");
  if (!existsSync(join(bin, "bin", "postgres.exe"))) cpSync(src, bin, { recursive: true });
  dir = mkdtempSync(join(tmpdir(), "mcs-pg-"));
  const data = join(dir, "data");
  const pw = join(dir, "pw");
  writeFileSync(pw, "local-test");
  execFileSync(join(bin, "bin", "initdb.exe"), [`--pgdata=${data}`, "--auth=scram-sha-256", "--username=postgres", `--pwfile=${pw}`, "--encoding=UTF8", "--lc-messages=C"], { stdio: "ignore" });
  const port = 20000 + Math.floor(Math.random() * 20000);
  server = { stop: async () => execFileSync(join(bin, "bin", "pg_ctl.exe"), ["stop", "-D", data, "-m", "fast", "-w"], { stdio: "ignore" }) };
  execFileSync(join(bin, "bin", "pg_ctl.exe"), ["start", "-D", data, "-w", "-l", join(dir, "log.txt"), "-o", `-p ${port} -c listen_addresses=127.0.0.1 -c max_connections=120`], { stdio: "ignore" });
  baseUrl = `127.0.0.1:${port}/postgres`;
  admin = new pg.Pool({ connectionString: `postgres://postgres:local-test@${baseUrl}`, max: 10 });
  // lo que trae Supabase: roles de la API y privilegios por defecto en public (como en TecniLauncher:
  // todo lo nuevo en public queda concedido a anon/authenticated/service_role, y no a PUBLIC)
  await admin.query(`create role anon nologin; create role authenticated nologin; create role service_role nologin bypassrls;
    create role authenticator noinherit login password 'local-test'; grant anon, authenticated, service_role to authenticator;
    create schema extensions; grant usage on schema extensions to anon, authenticated, service_role;
    grant usage on schema public to anon, authenticated, service_role;
    alter default privileges in schema public grant all on tables to anon, authenticated, service_role;
    alter default privileges in schema public grant all on sequences to anon, authenticated, service_role;
    alter default privileges in schema public revoke execute on functions from public;
    alter default privileges in schema public grant execute on functions to anon, authenticated, service_role;`);
  await admin.query(TECNILAUNCHER_SIM);
  baseline = await fingerprint();
  baselineData = await dataHash();
});

after(async () => {
  await api?.end();
  await admin?.end();
  await server?.stop();
  if (dir) rmSync(dir, { recursive: true, force: true });
});

const install = () => randomBytes(32).toString("hex");
const invite = async (max) => (await api.query("select multicast.multicast_beta_create_invite(p_label => 'pgtest', p_max_activations => $1) r", [max])).rows[0].r;
const activate = async (code, inst) => {
  const req = new Request("https://x.invalid", { method: "POST", headers: { "x-forwarded-for": `10.1.${Math.floor(Math.random() * 250)}.${Math.floor(Math.random() * 250)}` }, body: JSON.stringify({ action: "activate", code, installation_id: inst }) });
  return (await handleActivate(req, deps)).json();
};
const counts = async (id) => (await admin.query("select activation_count c, (select count(*)::int from multicast.multicast_beta_activations where invite_id = $1) n from multicast.multicast_beta_invites where id = $1", [id])).rows[0];

test("PostgreSQL real 17 con esquema simulado de TecniLauncher", async () => {
  const v = (await admin.query("select current_setting('server_version_num')::int v")).rows[0].v;
  assert.ok(v >= 170000, `PostgreSQL ${v}`);
  assert.ok(Object.keys(baseline).length >= 11, "categorías de la huella");
  console.log(`   PostgreSQL ${v} local y desechable; huella base con ${Object.keys(baseline).length} categorías`);
});

test("apply-migration: si la migración tocara algo ajeno, se deshace todo", async () => {
  const c = await admin.connect();
  try {
    const bad = { ...f, migration: `${f.migration}\nalter table public.perfiles add column intrusa int;` };
    await assert.rejects(run(c, { mode: "prueba", log: quiet, f: bad }), /no son de MultiCast \(columns\)/);
    const bad2 = { ...f, migration: `${f.migration}\ngrant select on public.amigos to multicast_beta_api;` };
    await assert.rejects(run(c, { mode: "prueba", log: quiet, f: bad2 }), /no son de MultiCast \(tables\)/);
  } finally { c.release(); }
  assert.deepEqual(await fingerprint(), baseline);
  assert.equal((await admin.query("select to_regnamespace('multicast') is null as v")).rows[0].v, true, "no quedó nada");
});

test("apply-migration modo prueba: valida y no deja nada", async () => {
  const c = await admin.connect();
  try { assert.deepEqual(await run(c, { mode: "prueba", log: quiet }), { ok: true, committed: false, changed: [] }); } finally { c.release(); }
  assert.equal((await admin.query("select to_regnamespace('multicast') is null and not exists (select 1 from pg_roles where rolname = 'multicast_beta_api') as v")).rows[0].v, true);
  assert.deepEqual(await fingerprint(), baseline);
});

test("apply-migration rechaza si alguna función ajena quedara ejecutable por el rol nuevo (vía PUBLIC)", async () => {
  // PUBLIC concede EXECUTE por defecto: una función de TecniLauncher abierta a PUBLIC también
  // sería usable por multicast_beta_api. La herramienta lo detecta y no aplica.
  await admin.query("create function public.abierta() returns int language sql as 'select 1'");
  const c = await admin.connect();
  try {
    await assert.rejects(run(c, { mode: "prueba", log: quiet }), /ejecutar funciones ajenas: abierta/);
  } finally { c.release(); await admin.query("drop function public.abierta()"); }
  assert.deepEqual(await fingerprint(), baseline);
});

test("apply-migration modo aplicar sin confirmar: ROLLBACK", async () => {
  const c = await admin.connect();
  try { assert.equal((await run(c, { mode: "aplicar", log: quiet, confirm: async () => false })).committed, false); } finally { c.release(); }
  assert.equal((await admin.query("select to_regnamespace('multicast') is null as v")).rows[0].v, true);
});

test("apply-migration modo aplicar: TecniLauncher intacto (huella y datos)", async () => {
  const c = await admin.connect();
  try { assert.equal((await run(c, { mode: "aplicar", log: quiet, confirm: async () => true })).committed, true); } finally { c.release(); }
  assert.deepEqual(await fingerprint(), baseline, "ningún objeto ajeno cambió");
  assert.equal(await dataHash(), baselineData, "datos de TecniLauncher idénticos");
  const h = (await admin.query("select name from supabase_migrations.schema_migrations where version = '20261216120000'")).rows;
  assert.deepEqual(h, [{ name: "multicast_beta_access" }]);
  // aplicar dos veces se rechaza sin tocar nada
  const c2 = await admin.connect();
  try { await assert.rejects(run(c2, { mode: "aplicar", log: quiet, confirm: async () => true }), /ya está aplicada/); } finally { c2.release(); }

  // el responsable activa el inicio de sesión del rol (aquí con una contraseña local de prueba)
  await admin.query("alter role multicast_beta_api login password 'local-test-api'");
  api = new pg.Pool({ connectionString: `postgres://multicast_beta_api:local-test-api@${baseUrl}`, max: 40 });
  const jwk = generateKeyPairSync("ed25519").privateKey.export({ format: "jwk" });
  const hex = (s) => Buffer.from(s.replace(/-/g, "+").replace(/_/g, "/"), "base64").toString("hex");
  deps = { rpc: sqlRpc(async (text, params) => (await api.query(text, params)).rows), signer: await ed25519Signer(hex(jwk.d), hex(jwk.x)), ipPerHour: 100000, installPerHour: 100000 };
});

test("rol multicast_beta_api: no puede leer ni ejecutar nada de TecniLauncher", async () => {
  for (const s of ["select * from public.perfiles", "select * from public.amigos", "select * from public.catalogo_skins", "select * from auth.users",
    "select * from supabase_migrations.schema_migrations", "select public.contar_editor()", "select public.amigos_overview(gen_random_uuid())",
    "insert into public.catalogo_skins (nombre) values ('x')"]) {
    await assert.rejects(api.query(s), /permission denied/, s);
  }
});

test("rol multicast_beta_api: sin acceso directo a las tablas de MultiCast; solo funciones", async () => {
  for (const t of ["invites", "activations", "rate", "admins"]) {
    await assert.rejects(api.query(`select * from multicast.multicast_beta_${t}`), /permission denied/, t);
    await assert.rejects(api.query(`delete from multicast.multicast_beta_${t}`), /permission denied/, t);
  }
  await assert.rejects(api.query("select multicast.multicast_beta_code_hash('x')"), /permission denied/, "funciones internas tampoco");
  assert.equal((await api.query("select multicast.multicast_beta_is_admin('00000000-0000-0000-0000-000000000000') r")).rows[0].r, false);
  await assert.rejects(api.query("create table multicast.x (id int)"), /permission denied/);
  await assert.rejects(api.query("create table public.x (id int)"), /permission denied/);
});

test("roles de la API de Supabase (anon/authenticated/service_role): sin acceso a multicast", async () => {
  const c = await admin.connect();
  try {
    for (const role of ["anon", "authenticated", "service_role"]) {
      await c.query(`set role ${role}`);
      await assert.rejects(c.query("select * from multicast.multicast_beta_invites"), /permission denied/, role);
      await assert.rejects(c.query("select multicast.multicast_beta_list_invites()"), /permission denied/, role);
      await c.query("reset role");
    }
    // y TecniLauncher sigue funcionando para ellos como antes
    await c.query("set role anon");
    assert.equal((await c.query("select public.contar_editor() n")).rows[0].n, 6);
    assert.equal((await c.query("select count(*)::int n from public.perfiles")).rows[0].n, 6, "política de lectura intacta");
    await c.query("reset role");
  } finally { await c.query("reset role").catch(() => {}); c.release(); }
});

test("concurrencia real (rol dedicado): 60 instalaciones distintas a la vez contra 5 plazas", async () => {
  const inv = await invite(5);
  const r = await Promise.all(Array.from({ length: 60 }, () => activate(inv.code, install())));
  assert.equal(r.filter((x) => x.ok).length, 5);
  assert.equal(r.filter((x) => x.error === "full").length, 55);
  assert.deepEqual(await counts(inv.id), { c: 5, n: 5 });
});

test("concurrencia real: la misma instalación 25 veces a la vez consume una sola plaza", async () => {
  const inv = await invite(3);
  const inst = install();
  const r = await Promise.all(Array.from({ length: 25 }, () => activate(inv.code, inst)));
  assert.ok(r.every((x) => x.ok), JSON.stringify(r.find((x) => !x.ok)));
  assert.equal(new Set(r.map((x) => JSON.parse(x.license.datos).activation)).size, 1);
  assert.deepEqual(await counts(inv.id), { c: 1, n: 1 });
});

test("concurrencia real: mezcla de reintentos y nuevas instalaciones (10 rondas)", async () => {
  for (let round = 0; round < 10; round++) {
    const inv = await invite(4);
    const insts = Array.from({ length: 8 }, install);
    const r = await Promise.all(insts.flatMap((i) => [activate(inv.code, i), activate(inv.code, i), activate(inv.code, i)]));
    assert.equal(new Set(r.filter((x) => x.ok).map((x) => JSON.parse(x.license.datos).install)).size, 4, `ronda ${round}`);
    assert.deepEqual(await counts(inv.id), { c: 4, n: 4 });
  }
});

test("concurrencia real: revocar mientras se activa no deja estados incoherentes", async () => {
  const inv = await invite(50);
  const work = Array.from({ length: 30 }, () => activate(inv.code, install()));
  work.push(api.query("select multicast.multicast_beta_revoke_invite($1)", [inv.id]));
  await Promise.all(work);
  assert.equal((await activate(inv.code, install())).error, "invalid_code");
  const c = await counts(inv.id);
  assert.equal(c.c, c.n, "contador = filas reales");
});

test("la base de datos impide superar el límite aunque falle la lógica (CHECK)", async () => {
  const inv = await invite(1);
  await assert.rejects(admin.query("update multicast.multicast_beta_invites set activation_count = 2 where id = $1", [inv.id]), /check/i);
});

test("auditoría del esquema multicast (equivalente a los avisos de Supabase)", async () => {
  const q = (s) => admin.query(s).then((r) => r.rows);
  assert.deepEqual(await q("select relname from pg_class c join pg_namespace n on n.oid = c.relnamespace where n.nspname = 'multicast' and relkind = 'r' and not (relrowsecurity and relforcerowsecurity)"), []);
  assert.deepEqual(await q("select tablename from pg_policies where schemaname = 'multicast'"), [], "sin políticas");
  assert.deepEqual(await q(`select p.proname from pg_proc p join pg_namespace n on n.oid = p.pronamespace where n.nspname = 'multicast'
      and (not exists (select 1 from unnest(coalesce(p.proconfig, '{}')) c where c = 'search_path=""' or c = 'search_path=')
           or (not p.prosecdef and p.provolatile <> 'i'))`), [], "search_path vacío; definer salvo las inmutables");
  assert.deepEqual(await q("select relname from pg_class c join pg_namespace n on n.oid = c.relnamespace where n.nspname = 'public' and relname like 'multicast%'"), [], "nada en public");
  assert.deepEqual(await q("select proname from pg_proc p join pg_namespace n on n.oid = p.pronamespace where n.nspname = 'public' and proname like 'multicast%'"), []);
  const role = (await q("select rolsuper, rolcreaterole, rolcreatedb, rolbypassrls, rolinherit from pg_roles where rolname = 'multicast_beta_api'"))[0];
  assert.deepEqual(role, { rolsuper: false, rolcreaterole: false, rolcreatedb: false, rolbypassrls: false, rolinherit: false });
  assert.deepEqual(await q("select roleid::regrole::text r from pg_auth_members where member = 'multicast_beta_api'::regrole"), [], "no hereda ningún rol");
});

test("reversión: elimina solo MultiCast y TecniLauncher queda idéntico; se puede volver a aplicar", async () => {
  await api.end();
  api = null;
  const c = await admin.connect();
  try {
    assert.equal((await run(c, { mode: "revertir", log: quiet, confirm: async () => true })).committed, true);
  } finally { c.release(); }
  assert.deepEqual(await fingerprint(), baseline, "huella idéntica a la de antes de aplicar");
  assert.equal(await dataHash(), baselineData, "datos idénticos");
  assert.equal((await admin.query("select to_regnamespace('multicast') is null and not exists (select 1 from pg_roles where rolname = 'multicast_beta_api') and not exists (select 1 from supabase_migrations.schema_migrations where version = '20261216120000') as v")).rows[0].v, true);
  const c2 = await admin.connect();
  try {
    assert.equal((await run(c2, { mode: "prueba", log: quiet })).ok, true, "tras revertir, se puede volver a aplicar");
  } finally { c2.release(); }
});
