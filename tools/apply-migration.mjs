#!/usr/bin/env node
// Aplica, prueba o revierte la migración de MultiCast en el proyecto compartido (TecniLauncher)
// DENTRO DE UNA TRANSACCIÓN y con red de seguridad:
//   1. huella de todo lo que no es de MultiCast (supabase/sql/tecnilauncher_fingerprint.sql)
//   2. migración (o reversión)
//   3. huella otra vez: si cambió CUALQUIER cosa ajena → ROLLBACK automático
//   4. comprobaciones de seguridad del esquema nuevo
//   5. modo «prueba»: ROLLBACK siempre (no deja nada); «aplicar»/«revertir»: COMMIT tras confirmar
//
//   cd tools; npm install          (solo la primera vez: instala el driver pg)
//   $env:MCS_ADMIN_DB_URL = "<cadena de conexión del rol postgres: Connect → Session pooler>"
//   node tools/apply-migration.mjs --ref <ref del proyecto> --modo prueba
//   node tools/apply-migration.mjs --ref <ref> --modo aplicar
//   node tools/apply-migration.mjs --ref <ref> --modo revertir
//
// La cadena de conexión (con la contraseña) solo se lee del entorno o del teclado; no se guarda.
import { readFileSync } from "node:fs";
import readline from "node:readline";

const here = (p) => new URL(`../${p}`, import.meta.url);
export const VERSION = "20261216120000";
export const NAME = "multicast_beta_access";
export const files = () => ({
  migration: readFileSync(here(`supabase/migrations/${VERSION}_${NAME}.sql`), "utf8"),
  rollback: readFileSync(here(`supabase/rollback/${VERSION}_${NAME}.down.sql`), "utf8"),
  fingerprint: readFileSync(here("supabase/sql/tecnilauncher_fingerprint.sql"), "utf8"),
});

async function fingerprint(client, sql) {
  const rows = (await client.query(sql)).rows;
  return Object.fromEntries(rows.map((r) => [r.categoria, `${r.elementos}:${r.huella}`]));
}

function diff(a, b) {
  return [...new Set([...Object.keys(a), ...Object.keys(b)])].filter((k) => a[k] !== b[k]);
}

async function checksAfterApply(client) {
  const q = async (s) => (await client.query(s)).rows;
  const problems = [];
  const role = (await q("select rolcanlogin, rolsuper, rolcreaterole, rolcreatedb, rolbypassrls from pg_roles where rolname = 'multicast_beta_api'"))[0];
  if (!role) problems.push("falta el rol multicast_beta_api");
  else if (role.rolsuper || role.rolcreaterole || role.rolcreatedb || role.rolbypassrls) problems.push("el rol multicast_beta_api tiene atributos de más");
  const rls = await q("select relname from pg_class c join pg_namespace n on n.oid = c.relnamespace where n.nspname = 'multicast' and relkind = 'r' and not (relrowsecurity and relforcerowsecurity)");
  if (rls.length) problems.push(`tablas sin RLS forzado: ${rls.map((r) => r.relname).join(", ")}`);
  const exposed = await q(`select r.rolname from pg_roles r where r.rolname in ('anon', 'authenticated', 'service_role', 'authenticator')
      and has_schema_privilege(r.rolname, 'multicast', 'usage')`);
  if (exposed.length) problems.push(`roles de la API con acceso al esquema multicast: ${exposed.map((r) => r.rolname).join(", ")}`);
  const fnPublic = await q(`select p.proname from pg_proc p join pg_namespace n on n.oid = p.pronamespace where n.nspname = 'multicast'
      and (p.proacl is null or p.proacl::text ~ '(^|[{,])=X')`);
  if (fnPublic.length) problems.push(`funciones ejecutables por PUBLIC: ${fnPublic.map((r) => r.proname).join(", ")}`);
  const tablesForRole = await q(`select c.relname from pg_class c join pg_namespace n on n.oid = c.relnamespace
      where c.relkind in ('r', 'v', 'm', 'p') and n.nspname not in ('pg_catalog', 'information_schema')
        and has_schema_privilege('multicast_beta_api', n.oid, 'usage')
        and has_table_privilege('multicast_beta_api', c.oid, 'select,insert,update,delete')`);
  if (tablesForRole.length) problems.push(`multicast_beta_api puede tocar tablas directamente: ${tablesForRole.map((r) => r.relname).join(", ")}`);
  // lo que PUBLIC tenga (p. ej. una función de TecniLauncher sin REVOKE ... FROM PUBLIC) lo tendría también el rol
  const foreignFns = await q(`select p.proname from pg_proc p join pg_namespace n on n.oid = p.pronamespace
      where n.nspname not in ('pg_catalog', 'information_schema', 'multicast')
        and has_schema_privilege('multicast_beta_api', n.oid, 'usage')
        and has_function_privilege('multicast_beta_api', p.oid, 'execute')`);
  if (foreignFns.length) problems.push(`multicast_beta_api podría ejecutar funciones ajenas: ${foreignFns.map((r) => r.proname).join(", ")}`);
  const fnCount = (await q("select count(*)::int n from pg_proc p join pg_namespace n on n.oid = p.pronamespace where n.nspname = 'multicast'"))[0].n;
  if (fnCount !== 12) problems.push(`se esperaban 12 funciones en multicast y hay ${fnCount}`);
  return problems;
}

/** Núcleo (también lo usan las pruebas). `confirm()` devuelve true para hacer COMMIT. */
export async function run(client, { mode, confirm = async () => false, log = console.log, f = files() }) {
  if (!["prueba", "aplicar", "revertir"].includes(mode)) throw new Error("modo: prueba | aplicar | revertir");
  await client.query("begin");
  let committed = false;
  try {
    await client.query("set local lock_timeout = '5s'; set local statement_timeout = '120s'");
    const exists = (await client.query("select to_regnamespace('multicast') is not null as e")).rows[0].e;
    const hasHistory = (await client.query("select to_regclass('supabase_migrations.schema_migrations') is not null as e")).rows[0].e;
    const inHistory = hasHistory && (await client.query("select count(*)::int n from supabase_migrations.schema_migrations where version = $1", [VERSION])).rows[0].n > 0;
    if ((mode === "aplicar" || mode === "prueba") && (exists || inHistory)) throw new Error("La migración ya está aplicada (existe el esquema multicast o su versión en el historial).");
    if (mode === "revertir" && !exists) throw new Error("No hay nada que revertir: no existe el esquema multicast.");

    const before = await fingerprint(client, f.fingerprint);
    log(`Huella previa: ${Object.keys(before).length} categorías.`);
    await client.query(mode === "revertir" ? f.rollback : f.migration);
    const after = await fingerprint(client, f.fingerprint);
    const changed = diff(before, after);
    if (changed.length) throw new Error(`Cambiaría objetos que no son de MultiCast (${changed.join(", ")}). Se deshace todo.`);
    log("Huella posterior idéntica: nada ajeno a MultiCast ha cambiado.");

    if (mode !== "revertir") {
      const problems = await checksAfterApply(client);
      if (problems.length) throw new Error(`Comprobaciones de seguridad fallidas: ${problems.join("; ")}`);
      log("Comprobaciones de seguridad del esquema multicast: correctas.");
      if (hasHistory) {
        await client.query("insert into supabase_migrations.schema_migrations (version, name) values ($1, $2)", [VERSION, NAME]);
        log("Versión registrada en el historial de migraciones.");
      }
    } else {
      const left = (await client.query("select (select count(*) from pg_roles where rolname = 'multicast_beta_api') + (select count(*) from pg_namespace where nspname = 'multicast') as n")).rows[0].n;
      if (Number(left) !== 0) throw new Error("La reversión dejó restos de MultiCast.");
      log("Reversión completa: no queda nada de MultiCast.");
    }

    if (mode === "prueba") {
      await client.query("rollback");
      log("Modo prueba: todo deshecho (ROLLBACK). No ha cambiado nada.");
      return { ok: true, committed: false, changed: [] };
    }
    if (!(await confirm())) {
      await client.query("rollback");
      log("Cancelado: ROLLBACK. No ha cambiado nada.");
      return { ok: false, committed: false, changed: [] };
    }
    await client.query("commit");
    committed = true;
    log(mode === "aplicar" ? "COMMIT: migración aplicada." : "COMMIT: MultiCast eliminado del proyecto.");
    return { ok: true, committed: true, changed: [] };
  } catch (e) {
    if (!committed) await client.query("rollback").catch(() => {});
    throw e;
  }
}

function ask(q, hidden = false) {
  return new Promise((res) => {
    const rl = readline.createInterface({ input: process.stdin, output: process.stdout, terminal: true });
    if (hidden) rl._writeToOutput = (s) => { if (s.includes(q)) process.stdout.write(s); };
    rl.question(q, (a) => { rl.close(); if (hidden) process.stdout.write("\n"); res(a); });
  });
}

if (import.meta.url === `file:///${process.argv[1].replace(/\\/g, "/")}` || process.argv[1]?.endsWith("apply-migration.mjs")) {
  const arg = (k) => { const i = process.argv.indexOf(`--${k}`); return i > 0 ? process.argv[i + 1] : undefined; };
  const ref = arg("ref"), mode = arg("modo");
  if (!/^[a-z0-9]{20}$/.test(ref ?? "") || !mode) {
    console.error("uso: node tools/apply-migration.mjs --ref <ref del proyecto> --modo prueba|aplicar|revertir");
    process.exit(2);
  }
  const url = process.env.MCS_ADMIN_DB_URL || (await ask("Cadena de conexión (rol postgres, Session pooler): ", true));
  // la cadena debe ser del proyecto indicado (usuario postgres.<ref> o host db.<ref>.supabase.co)
  if (!url.includes(`.${ref}`) && !url.includes(`db.${ref}.`)) {
    console.error("La cadena de conexión no corresponde al proyecto indicado. No se hace nada.");
    process.exit(2);
  }
  const { default: pg } = await import("pg");
  const client = new pg.Client({ connectionString: url, ssl: { rejectUnauthorized: false }, application_name: "multicast-apply-migration" });
  await client.connect();
  try {
    const word = mode === "aplicar" ? "APLICAR" : "REVERTIR";
    const r = await run(client, {
      mode,
      confirm: async () => (await ask(`\nTodo correcto. Escribe ${word} para confirmar (cualquier otra cosa deshace): `)) === word,
    });
    process.exitCode = r.ok ? 0 : 1;
  } catch (e) {
    console.error(`\nERROR: ${e.message}`);
    process.exitCode = 1;
  } finally {
    await client.end();
  }
}
