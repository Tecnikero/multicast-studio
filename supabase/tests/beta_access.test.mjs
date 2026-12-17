// Pruebas aisladas: migración real en Postgres embebido (PGlite) + Edge Functions reales.
// Sin red, sin Supabase, sin credenciales. `cd supabase/tests && npm install && npm test`
import { test, before } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, writeFileSync, mkdirSync, existsSync } from "node:fs";
import { generateKeyPairSync, verify, createPublicKey, randomBytes } from "node:crypto";
import { PGlite } from "@electric-sql/pglite";
import { pgcrypto } from "@electric-sql/pglite/contrib/pgcrypto";
import { ed25519Signer, handleActivate, handleAdmin, sha256Hex, projectKeys, keyHeaders, sqlRpc } from "../functions/_shared/multicast_beta.ts";

const here = new URL(".", import.meta.url);
let db, deps, adminDeps, pubHex, keyObj;

const hex = (b) => Buffer.from(b).toString("hex");
const b64d = (s) => Buffer.from(s.replace(/-/g, "+").replace(/_/g, "/"), "base64");

before(async () => {
  db = await PGlite.create({ extensions: { pgcrypto } });
  await db.exec("create role anon; create role authenticated; create role service_role; create schema if not exists extensions;");
  await db.exec(readFileSync(new URL("../migrations/20261216120000_multicast_beta_access.sql", here), "utf8"));
  const { privateKey, publicKey } = generateKeyPairSync("ed25519");
  const jwk = privateKey.export({ format: "jwk" });
  pubHex = hex(b64d(jwk.x));
  keyObj = publicKey;
  // mismo adaptador que la Edge Function (sqlRpc), sobre PGlite
  const rpc = sqlRpc(async (text, params) => (await db.query(text, params)).rows);
  deps = { rpc, signer: await ed25519Signer(hex(b64d(jwk.d)), pubHex), ipPerHour: 1000, installPerHour: 1000 };
  adminDeps = { ...deps, getUser: async (t) => (t === "token-admin" ? "11111111-1111-1111-1111-111111111111" : t === "token-otro" ? "22222222-2222-2222-2222-222222222222" : null) };
  await db.query("insert into multicast.multicast_beta_admins (user_id) values ('11111111-1111-1111-1111-111111111111')");
});

const newInstall = () => randomBytes(32).toString("hex");
const post = (body, ip = "10.0.0.1", headers = {}) =>
  new Request("https://x.invalid/functions/v1/multicast-beta-activate", { method: "POST", headers: { "content-type": "application/json", "x-forwarded-for": ip, ...headers }, body: JSON.stringify(body) });
async function activate(code, install, ip) {
  const r = await handleActivate(post({ action: "activate", code, installation_id: install, client_version: "0.2.0-beta.1" }, ip), deps);
  return { status: r.status, ...(await r.json()) };
}
async function admin(body, token = "token-admin") {
  const r = await handleAdmin(new Request("https://x.invalid/admin", { method: "POST", headers: { authorization: `Bearer ${token}` }, body: JSON.stringify(body) }), adminDeps);
  return { status: r.status, ...(await r.json()) };
}
async function newInvite(opts = {}) {
  const j = await admin({ action: "create", max_activations: opts.max ?? 1, expires_at: opts.expires, label: opts.label ?? "prueba" });
  return j.invites[0];
}
function checkLicense(lic, install) {
  assert.ok(verify(null, Buffer.from(lic.datos), keyObj, Buffer.from(lic.firma, "hex")), "firma válida");
  const p = JSON.parse(lic.datos);
  assert.equal(p.product, "multicast-studio");
  assert.equal(p.scope, "beta");
  assert.equal(p.v, 1);
  assert.ok(p.exp > p.renew_after && p.renew_after > p.iat);
  return p;
}

test("los códigos son largos, aleatorios y se guardan solo como hash", async () => {
  const a = await newInvite();
  const b = await newInvite();
  assert.match(a.code, /^MCS(-[0-9A-HJKMNP-TV-Z]{5}){5}$/);
  assert.notEqual(a.code, b.code);
  const rows = (await db.query("select code_hash from multicast.multicast_beta_invites")).rows;
  assert.ok(rows.every((r) => /^[0-9a-f]{64}$/.test(r.code_hash)));
  const dump = JSON.stringify((await db.query("select * from multicast.multicast_beta_invites")).rows);
  assert.ok(!dump.includes(a.code.replace(/-/g, "").slice(3)), "el código en claro no está en la tabla");
  // normalización: minúsculas, sin guiones, O→0, I/L→1
  const sloppy = a.code.toLowerCase().replace(/-/g, " ").replace(/0/g, "o").replace(/1/g, "l");
  const h1 = (await db.query("select multicast.multicast_beta_code_hash($1) h", [a.code])).rows[0].h;
  const h2 = (await db.query("select multicast.multicast_beta_code_hash($1) h", [sloppy])).rows[0].h;
  assert.equal(h1, h2);
});

test("1·6·10 código válido: primera activación con autorización firmada", async () => {
  const inv = await newInvite();
  const install = newInstall();
  const r = await activate(inv.code, install);
  assert.equal(r.ok, true);
  const p = checkLicense(r.license, install);
  assert.equal(p.install, await sha256Hex(`mcs-install-v1:${install}`));
  // fixture para la prueba cruzada del cliente Rust
  mkdirSync(new URL("fixtures/", here), { recursive: true });
  // (solo si falta: así no cambia en cada ejecución; bórralo para regenerarlo)
  const fx = new URL("fixtures/license_from_edge.json", here);
  if (!existsSync(fx)) writeFileSync(fx, JSON.stringify({ pubkey: pubHex, installation_id: install, license: r.license }, null, 2));
});

test("2 código inválido y 11·12 entradas manipuladas", async () => {
  assert.equal((await activate("MCS-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA", newInstall())).error, "invalid_code");
  assert.equal((await activate("corto", newInstall())).error, "invalid_code");
  const bad = await handleActivate(new Request("https://x.invalid", { method: "POST", body: "{no json" }), deps);
  assert.equal(bad.status, 400);
  const badInstall = await handleActivate(post({ action: "activate", code: "MCS-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA", installation_id: "../../etc" }), deps);
  assert.equal(badInstall.status, 400);
  const get = await handleActivate(new Request("https://x.invalid", { method: "GET" }), deps);
  assert.equal(get.status, 400);
});

test("3 código expirado (fecha límite de canje)", async () => {
  const inv = await newInvite({ expires: "2020-01-01T00:00:00Z" });
  assert.equal((await activate(inv.code, newInstall())).error, "expired");
});

test("4 código revocado: misma respuesta que inválido", async () => {
  const inv = await newInvite();
  assert.equal((await admin({ action: "revoke_invite", invite_id: inv.id })).ok, true);
  assert.equal((await activate(inv.code, newInstall())).error, "invalid_code");
});

test("5·8 sin plazas: dos instalaciones con un código de una plaza", async () => {
  const inv = await newInvite({ max: 1 });
  assert.equal((await activate(inv.code, newInstall())).ok, true);
  assert.equal((await activate(inv.code, newInstall())).error, "full");
  const inv2 = await newInvite({ max: 2 });
  assert.equal((await activate(inv2.code, newInstall())).ok, true);
  assert.equal((await activate(inv2.code, newInstall())).ok, true);
  assert.equal((await activate(inv2.code, newInstall())).error, "full");
});

test("7·17 reintentos de la misma instalación no consumen plazas", async () => {
  const inv = await newInvite({ max: 2 });
  const install = newInstall();
  const a = await activate(inv.code, install);
  const b = await activate(inv.code, install);
  const c = await activate(inv.code.toLowerCase(), install);
  assert.ok(a.ok && b.ok && c.ok);
  assert.equal(JSON.parse(a.license.datos).activation, JSON.parse(c.license.datos).activation);
  const row = (await db.query("select activation_count from multicast.multicast_beta_invites where id = $1", [inv.id])).rows[0];
  assert.equal(row.activation_count, 1);
});

test("9 activaciones simultáneas no superan el límite", async () => {
  const inv = await newInvite({ max: 3 });
  const results = await Promise.all(Array.from({ length: 12 }, () => activate(inv.code, newInstall())));
  assert.equal(results.filter((r) => r.ok).length, 3);
  assert.equal(results.filter((r) => r.error === "full").length, 9);
  const row = (await db.query("select activation_count, (select count(*)::int from multicast.multicast_beta_activations where invite_id = $1) n from multicast.multicast_beta_invites where id = $1", [inv.id])).rows[0];
  assert.equal(row.activation_count, 3);
  assert.equal(row.n, 3);
  // y la propia base de datos lo impide aunque la lógica fallara (CHECK)
  await assert.rejects(db.query("update multicast.multicast_beta_invites set activation_count = max_activations + 1 where id = $1", [inv.id]));
});

test("18 revocación y renovación", async () => {
  const inv = await newInvite({ max: 2 });
  const install = newInstall();
  const r = await activate(inv.code, install);
  const act = JSON.parse(r.license.datos).activation;
  const renew = async (id = act, inst = install) => (await (await handleActivate(post({ action: "renew", activation_id: id, installation_id: inst }), deps)).json());
  const ok = await renew();
  assert.equal(ok.ok, true);
  checkLicense(ok.license, install);
  assert.equal((await renew(act, newInstall())).error, "revoked", "otra instalación no puede renovar esta activación");
  // revocar la instalación concreta
  const acts = (await admin({ action: "list_activations", invite_id: inv.id })).activations;
  assert.equal(acts.length, 1);
  assert.ok(acts[0].installation.length === 12, "solo se muestra un prefijo del hash");
  assert.equal((await admin({ action: "revoke_activation", activation_id: act, free_slot: true })).ok, true);
  assert.equal((await renew()).error, "revoked");
  // no se reactiva sola con el mismo código; la plaza liberada sirve a otra instalación
  assert.equal((await activate(inv.code, install)).error, "invalid_code");
  assert.equal((await activate(inv.code, newInstall())).ok, true);
  // revocar la invitación entera corta la renovación del resto
  const inv2 = await newInvite();
  const inst2 = newInstall();
  const act2 = JSON.parse((await activate(inv2.code, inst2)).license.datos).activation;
  await admin({ action: "revoke_invite", invite_id: inv2.id });
  assert.equal((await renew(act2, inst2)).error, "revoked");
});

test("una invitación caducada no corta las activaciones ya hechas", async () => {
  const inv = await newInvite();
  const install = newInstall();
  const act = JSON.parse((await activate(inv.code, install)).license.datos).activation;
  await db.query("update multicast.multicast_beta_invites set expires_at = now() - interval '1 day' where id = $1", [inv.id]);
  const r = await (await handleActivate(post({ action: "renew", activation_id: act, installation_id: install }), deps)).json();
  assert.equal(r.ok, true);
});

test("17 límite de solicitudes por IP", async () => {
  const strict = { ...deps, ipPerHour: 3, installPerHour: 1000 };
  const ip = "203.0.113.9";
  const codes = [];
  for (let i = 0; i < 5; i++) {
    const r = await handleActivate(post({ action: "activate", code: "MCS-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA", installation_id: newInstall() }, ip), strict);
    codes.push(r.status);
  }
  assert.deepEqual(codes, [200, 200, 200, 429, 429]);
  // otra IP no se ve afectada
  assert.equal((await handleActivate(post({ action: "activate", code: "MCS-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA", installation_id: newInstall() }, "203.0.113.10"), strict)).status, 200);
});

test("16 fallo de la base de datos: 503 sin detalles", async () => {
  const broken = { ...deps, rpc: async () => { throw new Error("conexión rechazada a db.secreta:5432"); } };
  const r = await handleActivate(post({ action: "activate", code: "MCS-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA", installation_id: newInstall() }), broken);
  assert.equal(r.status, 503);
  const body = await r.text();
  assert.ok(!body.includes("secreta"));
  assert.equal(JSON.parse(body).error, "unavailable");
});

test("ping", async () => {
  const r = await handleActivate(post({ action: "ping" }), deps);
  assert.deepEqual(await r.json(), { ok: true, service: "multicast-beta" });
});

test("administración exige usuario autenticado y en la lista", async () => {
  assert.equal((await admin({ action: "list_invites" }, "")).status, 401);
  assert.equal((await admin({ action: "list_invites" }, "token-falso")).status, 403);
  assert.equal((await admin({ action: "list_invites" }, "token-otro")).status, 403);
  const l = await admin({ action: "list_invites" });
  assert.equal(l.ok, true);
  assert.ok(l.invites.length > 5);
  assert.ok(!JSON.stringify(l).includes("code_hash"), "no se exponen los hashes");
  const inv = await newInvite({ max: 1 });
  assert.equal((await admin({ action: "set_max", invite_id: inv.id, max_activations: 5 })).ok, true);
  const many = await admin({ action: "create", count: 3, max_activations: 2, label: "lote" });
  assert.equal(many.invites.length, 3);
});

test("la API pública (anon/authenticated) no puede tocar tablas ni funciones", async () => {
  for (const role of ["anon", "authenticated"]) {
    await db.exec(`set role ${role}`);
    await assert.rejects(db.query("select * from multicast.multicast_beta_invites"), /permission denied/);
    await assert.rejects(db.query("select * from multicast.multicast_beta_activations"), /permission denied/);
    await assert.rejects(db.query("select multicast.multicast_beta_create_invite()"), /permission denied/);
    await assert.rejects(db.query("select multicast.multicast_beta_activate('x', repeat('a',64))"), /permission denied/);
    await db.exec("reset role");
  }
  const rls = (await db.query("select relname, relrowsecurity from pg_class where relname like 'multicast_beta_%' and relkind = 'r'")).rows;
  assert.equal(rls.length, 4);
  assert.ok(rls.every((r) => r.relrowsecurity));
});

test("claves del proyecto: nuevas sb_… y heredadas", async () => {
  const env = { SUPABASE_SECRET_KEYS: '{"default":"sb_secret_X"}', SUPABASE_PUBLISHABLE_KEYS: '{"default":"sb_publishable_Y"}', SUPABASE_SERVICE_ROLE_KEY: "eyJold" };
  assert.deepEqual(projectKeys((k) => env[k]), { secret: "sb_secret_X", publishable: "sb_publishable_Y" });
  assert.deepEqual(projectKeys((k) => ({ SUPABASE_SERVICE_ROLE_KEY: "eyJa", SUPABASE_ANON_KEY: "eyJb" })[k]), { secret: "eyJa", publishable: "eyJb" });
  assert.equal(projectKeys((k) => ({ SUPABASE_SECRET_KEYS: "no-json", SUPABASE_SERVICE_ROLE_KEY: "eyJc" })[k]).secret, "eyJc");
  assert.deepEqual(keyHeaders("sb_secret_X"), { apikey: "sb_secret_X" }, "las claves nuevas no van como Bearer");
  assert.ok(keyHeaders("eyJabc").Authorization);
  // sqlRpc: solo funciones permitidas, argumentos con nombre seguro, esquema multicast
  const seen = [];
  const q = async (text, params) => { seen.push({ text, params }); return [{ r: true }]; };
  assert.equal(await sqlRpc(q)("multicast_beta_is_admin", { p_user_id: "u" }), true);
  assert.equal(seen[0].text, "select multicast.multicast_beta_is_admin(p_user_id => $1) as r");
  assert.deepEqual(seen[0].params, ["u"]);
  await assert.rejects(sqlRpc(q)("amigos_overview", { p_me: "x" }), /no permitida/, "no puede llamar funciones de TecniLauncher");
  await assert.rejects(sqlRpc(q)("multicast_beta_is_admin", { "p_x); drop table x; --": 1 }), /no válido/);
});
