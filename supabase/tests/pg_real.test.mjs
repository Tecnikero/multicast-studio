// Pruebas contra un PostgreSQL REAL (varias conexiones simultáneas de verdad):
// - por defecto, un PostgreSQL 17 local y desechable (binarios oficiales del paquete embedded-postgres);
// - o, si se define MCS_PG_URL, la base indicada (p. ej. el proyecto nuevo ANTES de abrir la beta).
//   En ese caso no se crean roles y al terminar se borran las invitaciones de prueba («pgtest-»).
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, mkdtempSync, rmSync, existsSync, cpSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomBytes, generateKeyPairSync } from "node:crypto";
import pg from "pg";
import { ed25519Signer, handleActivate } from "../functions/_shared/multicast_beta.ts";

const remote = process.env.MCS_PG_URL;
let server, dir, pool, deps;
const migration = readFileSync(new URL("../migrations/20261216120000_multicast_beta_access.sql", import.meta.url), "utf8");
const LABEL = `pgtest-${Date.now()}`;

before(async () => {
  let url = remote;
  if (!remote) {
    // binarios oficiales de PostgreSQL 17 (paquete @embedded-postgres/windows-x64), copiados a una
    // ruta corta: Windows no lanza ejecutables con rutas de más de 260 caracteres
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
    execFileSync(join(bin, "bin", "pg_ctl.exe"), ["start", "-D", data, "-w", "-l", join(dir, "log.txt"), "-o", `-p ${port} -c listen_addresses=127.0.0.1 -c max_connections=100`], { stdio: "ignore" });
    url = `postgres://postgres:local-test@127.0.0.1:${port}/postgres`;
    const c = new pg.Client(url);
    await c.connect();
    // lo que Supabase ya trae: roles de la API y esquema extensions
    await c.query("create role anon nologin; create role authenticated nologin; create role service_role nologin bypassrls; create schema extensions;");
    // privilegios por defecto de Supabase: todo lo nuevo en public queda concedido a la API. La
    // migración debe retirarlos explícitamente (si no, estas pruebas de seguridad fallan).
    await c.query(`grant usage on schema public to anon, authenticated, service_role;
      alter default privileges in schema public grant all on tables to anon, authenticated, service_role;
      alter default privileges in schema public grant all on functions to anon, authenticated, service_role;
      alter default privileges in schema public grant all on sequences to anon, authenticated, service_role;`);
    await c.query(migration);
    await c.end();
  }
  pool = new pg.Pool({ connectionString: url, max: 40 });
  const rpc = async (fn, args) => {
    const names = Object.keys(args);
    const sql = `select public.${fn}(${names.map((k, i) => `${k} => $${i + 1}`).join(", ")}) as r`;
    return (await pool.query(sql, Object.values(args))).rows[0].r;
  };
  const jwk = generateKeyPairSync("ed25519").privateKey.export({ format: "jwk" });
  const hex = (s) => Buffer.from(s.replace(/-/g, "+").replace(/_/g, "/"), "base64").toString("hex");
  deps = { rpc, signer: await ed25519Signer(hex(jwk.d), hex(jwk.x)), ipPerHour: 100000, installPerHour: 100000 };
});

after(async () => {
  if (remote && pool) {
    const ids = (await pool.query("select id from public.multicast_beta_invites where label like 'pgtest-%'")).rows.map((r) => r.id);
    if (ids.length) {
      await pool.query("delete from public.multicast_beta_activations where invite_id = any($1)", [ids]);
      await pool.query("delete from public.multicast_beta_invites where id = any($1)", [ids]);
    }
    await pool.query("delete from public.multicast_beta_rate");
  }
  await pool?.end();
  await server?.stop();
  if (dir) rmSync(dir, { recursive: true, force: true });
});

const install = () => randomBytes(32).toString("hex");
const invite = async (max) => (await pool.query("select public.multicast_beta_create_invite(p_label => $1, p_max_activations => $2) r", [LABEL, max])).rows[0].r;
const activate = async (code, inst) => {
  const req = new Request("https://x.invalid", { method: "POST", headers: { "x-forwarded-for": `10.1.${Math.floor(Math.random() * 250)}.${Math.floor(Math.random() * 250)}` }, body: JSON.stringify({ action: "activate", code, installation_id: inst }) });
  return (await handleActivate(req, deps)).json();
};
const counts = async (id) => (await pool.query("select activation_count c, (select count(*)::int from public.multicast_beta_activations where invite_id = $1) n from public.multicast_beta_invites where id = $1", [id])).rows[0];

test("PostgreSQL real: versión y extensiones", async () => {
  const v = (await pool.query("select current_setting('server_version_num')::int v, (select extversion from pg_extension where extname = 'pgcrypto') pgcrypto")).rows[0];
  assert.ok(v.v >= 150000, `PostgreSQL ${v.v}`);
  assert.ok(v.pgcrypto);
  console.log(`   PostgreSQL ${v.v}, pgcrypto ${v.pgcrypto}${remote ? " (remoto)" : " (local desechable)"}`);
});

test("concurrencia real: 60 instalaciones distintas a la vez contra 5 plazas", async () => {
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
  const acts = new Set(r.map((x) => JSON.parse(x.license.datos).activation));
  assert.equal(acts.size, 1);
  assert.deepEqual(await counts(inv.id), { c: 1, n: 1 });
});

test("concurrencia real: mezcla de reintentos y nuevas instalaciones (10 rondas)", async () => {
  for (let round = 0; round < 10; round++) {
    const inv = await invite(4);
    const insts = Array.from({ length: 8 }, install);
    const r = await Promise.all(insts.flatMap((i) => [activate(inv.code, i), activate(inv.code, i), activate(inv.code, i)]));
    const ok = new Set(r.filter((x) => x.ok).map((x) => JSON.parse(x.license.datos).install));
    assert.equal(ok.size, 4, `ronda ${round}`);
    assert.deepEqual(await counts(inv.id), { c: 4, n: 4 });
  }
});

test("concurrencia real: revocar mientras se activa no deja estados incoherentes", async () => {
  const inv = await invite(50);
  const work = Array.from({ length: 30 }, () => activate(inv.code, install()));
  work.push(pool.query("select public.multicast_beta_revoke_invite($1)", [inv.id]));
  await Promise.all(work);
  const after = await activate(inv.code, install());
  assert.equal(after.error, "invalid_code");
  const c = await counts(inv.id);
  assert.equal(c.c, c.n, "contador = filas reales");
});

test("la base de datos impide superar el límite aunque falle la lógica (CHECK)", async () => {
  const inv = await invite(1);
  await assert.rejects(pool.query("update public.multicast_beta_invites set activation_count = 2 where id = $1", [inv.id]), /check/i);
});

test("seguridad: roles de la API sin acceso; funciones definer con search_path fijo", { skip: remote ? "solo en local (requiere cambiar de rol)" : false }, async () => {
  const c = await pool.connect();
  try {
    for (const role of ["anon", "authenticated"]) {
      await c.query(`set role ${role}`);
      for (const t of ["invites", "activations", "rate", "admins"]) {
        await assert.rejects(c.query(`select 1 from public.multicast_beta_${t} limit 1`), /permission denied/, `${role} ${t}`);
      }
      await assert.rejects(c.query("select public.multicast_beta_create_invite()"), /permission denied/);
      await assert.rejects(c.query("select public.multicast_beta_list_invites()"), /permission denied/);
      await c.query("reset role");
    }
    // service_role sí puede llamar a las funciones, pero tampoco tiene acceso directo a las tablas
    await c.query("set role service_role");
    assert.equal((await c.query("select public.multicast_beta_is_admin('00000000-0000-0000-0000-000000000000') r")).rows[0].r, false);
    await c.query("reset role");
  } finally {
    await c.query("reset role").catch(() => {});
    c.release();
  }
});

test("seguridad: auditoría del esquema (equivalente a los avisos de Supabase)", async () => {
  const q = (s) => pool.query(s).then((r) => r.rows);
  const noRls = await q("select relname from pg_class c join pg_namespace n on n.oid = c.relnamespace where n.nspname = 'public' and relkind = 'r' and relname like 'multicast_beta_%' and not (relrowsecurity and relforcerowsecurity)");
  assert.deepEqual(noRls, [], "RLS activado y forzado en todas");
  const policies = await q("select tablename from pg_policies where tablename like 'multicast_beta_%'");
  assert.deepEqual(policies, [], "sin políticas: nada es accesible por la API");
  const badFns = await q(`select p.proname from pg_proc p join pg_namespace n on n.oid = p.pronamespace
    where n.nspname = 'public' and p.proname like 'multicast_beta_%'
      and (not exists (select 1 from unnest(coalesce(p.proconfig, '{}')) c where c = 'search_path=""' or c = 'search_path=')
           or (not p.prosecdef and p.provolatile <> 'i'))`);
  assert.deepEqual(badFns, [], "todas con search_path vacío; las que tocan tablas, security definer (las inmutables puras no lo necesitan)");
  const publicExec = await q(`select p.proname from pg_proc p join pg_namespace n on n.oid = p.pronamespace
    where n.nspname = 'public' and p.proname like 'multicast_beta_%'
      and (has_function_privilege('anon', p.oid, 'execute') or has_function_privilege('authenticated', p.oid, 'execute'))`);
  assert.deepEqual(publicExec, [], "ninguna ejecutable por anon/authenticated");
  const tableGrants = await q(`select table_name, grantee, privilege_type from information_schema.role_table_grants
    where table_schema = 'public' and table_name like 'multicast_beta_%' and grantee in ('anon', 'authenticated', 'PUBLIC')`);
  assert.deepEqual(tableGrants, [], "sin permisos de tabla para la API pública");
  const plain = await q("select count(*)::int n from public.multicast_beta_invites where code_hash !~ '^[0-9a-f]{64}$'");
  assert.equal(plain[0].n, 0, "solo hashes");
});
