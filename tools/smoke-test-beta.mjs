#!/usr/bin/env node
// Comprobación tras el despliegue (no modifica datos; solo usa la clave PÚBLICA del proyecto).
//   $env:MCS_SUPABASE_URL = "https://<ref>.supabase.co"
//   $env:MCS_SUPABASE_PUBLISHABLE_KEY = "sb_publishable_..."
//   node tools/smoke-test-beta.mjs
// Opcional: $env:MCS_SMOKE_CODE = "<código de una invitación de prueba>" para probar una
// activación completa y verificar la firma con la clave pública de assets/beta_access.json.
import { randomBytes, createPublicKey, verify } from "node:crypto";
import { readFileSync } from "node:fs";

const url = process.env.MCS_SUPABASE_URL?.replace(/\/$/, "");
const pk = process.env.MCS_SUPABASE_PUBLISHABLE_KEY ?? process.env.MCS_SUPABASE_ANON_KEY;
if (!url?.startsWith("https://") || !pk) {
  console.error("Faltan MCS_SUPABASE_URL (https) o MCS_SUPABASE_PUBLISHABLE_KEY.");
  process.exit(2);
}
const fn = `${url}/functions/v1/multicast-beta-activate`;
let fails = 0;
const check = (ok, msg, extra = "") => { console.log(`${ok ? "OK   " : "FALLO"} ${msg}${extra ? ` (${extra})` : ""}`); if (!ok) fails++; };
const post = (u, body, headers = {}) => fetch(u, { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body) });
const apiHeaders = pk.startsWith("eyJ") ? { apikey: pk, Authorization: `Bearer ${pk}` } : { apikey: pk };

// 1. función pública
let r = await post(fn, { action: "ping" });
check(r.status === 200 && (await r.json()).ok === true, "activación: ping", `HTTP ${r.status}`);
r = await post(fn, { action: "activate", code: "MCS-00000-00000-00000-00000-00000", installation_id: randomBytes(32).toString("hex") });
const j = await r.json().catch(() => ({}));
check(r.status === 200 && j.error === "invalid_code", "activación: un código inexistente se rechaza", `HTTP ${r.status} ${j.error ?? ""}`);
r = await post(fn, { action: "activate", code: "x", installation_id: "../../etc" });
check(r.status === 400, "activación: entrada mal formada → 400", `HTTP ${r.status}`);

// 2. la API pública no ve las tablas ni puede llamar a las funciones
for (const t of ["multicast_beta_invites", "multicast_beta_activations", "multicast_beta_admins", "multicast_beta_rate"]) {
  r = await fetch(`${url}/rest/v1/${t}?select=*&limit=1`, { headers: apiHeaders });
  const body = await r.text();
  check(!r.ok || body.trim() === "[]", `API pública sin acceso a ${t}`, `HTTP ${r.status}`);
  if (r.ok && body.trim() === "[]") console.log("      (devuelve vacío en vez de error: revisa los permisos de la tabla)");
}
// el esquema propio `multicast` no está expuesto: pedirlo explícitamente también debe fallar
r = await fetch(`${url}/rest/v1/multicast_beta_invites?select=*&limit=1`, { headers: { ...apiHeaders, "Accept-Profile": "multicast" } });
check(!r.ok, "API pública no expone el esquema multicast", `HTTP ${r.status}`);
r = await post(`${url}/rest/v1/rpc/multicast_beta_list_invites`, {}, { ...apiHeaders, "Content-Profile": "multicast" });
check(!r.ok, "API pública no ejecuta funciones del esquema multicast", `HTTP ${r.status}`);
for (const f of ["multicast_beta_create_invite", "multicast_beta_list_invites", "multicast_beta_activate"]) {
  r = await post(`${url}/rest/v1/rpc/${f}`, {}, apiHeaders);
  check(!r.ok, `API pública no puede ejecutar ${f}`, `HTTP ${r.status}`);
}

// 3. administración exige sesión de administrador
r = await post(`${url}/functions/v1/multicast-beta-admin`, { action: "list_invites" }, { apikey: pk });
check(r.status === 401, "administración sin sesión → 401", `HTTP ${r.status}`);
r = await post(`${url}/functions/v1/multicast-beta-admin`, { action: "list_invites" }, { apikey: pk, Authorization: "Bearer no-es-un-token" });
check(r.status === 401 || r.status === 403, "administración con token falso → 401/403", `HTTP ${r.status}`);

// 4. (opcional) activación completa con una invitación de prueba
if (process.env.MCS_SMOKE_CODE) {
  const cfg = JSON.parse(readFileSync(new URL("../assets/beta_access.json", import.meta.url), "utf8"));
  r = await post(fn, { action: "activate", code: process.env.MCS_SMOKE_CODE, installation_id: randomBytes(32).toString("hex"), client_version: "smoke-test" });
  const a = await r.json().catch(() => ({}));
  check(a.ok === true, "activación completa con el código de prueba", a.error ?? "");
  if (a.ok && cfg.license_pubkey) {
    const key = createPublicKey({ key: { kty: "OKP", crv: "Ed25519", x: Buffer.from(cfg.license_pubkey, "hex").toString("base64url") }, format: "jwk" });
    check(verify(null, Buffer.from(a.license.datos), key, Buffer.from(a.license.firma, "hex")), "la firma coincide con la clave pública de la app");
    console.log("      Revoca ahora esa invitación de prueba: node tools/beta-admin.mjs revoke <id>");
  }
}

console.log(fails ? `\n${fails} comprobación(es) fallida(s). No abras la beta.` : "\nTodo correcto.");
process.exit(fails ? 1 : 0);
