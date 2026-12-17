#!/usr/bin/env node
// Comprobación de regresión de TecniLauncher desde fuera, SOLO LECTURA y con la clave publicable
// (la misma que lleva el propio launcher). Se ejecuta antes y después de integrar MultiCast y se
// comparan los resultados. No lee filas (solo cuenta con HEAD), no escribe y no llama a las Edge
// Functions de TecniLauncher (podrían tener efectos).
//
//   $env:MCS_TL_URL = "https://<ref>.supabase.co"
//   $env:MCS_TL_PUBLISHABLE_KEY = "sb_publishable_..."
//   node tools/tecnilauncher-regression.mjs --guardar "$env:USERPROFILE\tl-antes.json"
//   ... integrar MultiCast ...
//   node tools/tecnilauncher-regression.mjs --comparar "$env:USERPROFILE\tl-antes.json"
import { readFileSync, writeFileSync } from "node:fs";

// tablas con política de lectura pública en TecniLauncher (catálogo de políticas, 2026-12-17)
const TABLES = ["catalogo_capas", "catalogo_skins", "likes_capas", "likes_skins", "perfiles", "skins_y_capas"];

const url = (process.env.MCS_TL_URL ?? "").replace(/\/+$/, "");
const key = process.env.MCS_TL_PUBLISHABLE_KEY ?? process.env.MCS_TL_ANON_KEY ?? "";
if (!/^https:\/\/[a-z0-9]{20}\.supabase\.co$/.test(url) || !key) {
  console.error("Define MCS_TL_URL (https://<ref>.supabase.co) y MCS_TL_PUBLISHABLE_KEY.");
  process.exit(2);
}
if (key.startsWith("sb_secret_")) {
  console.error("Usa la clave PUBLICABLE, no la secreta.");
  process.exit(2);
}
const headers = key.startsWith("sb_") ? { apikey: key } : { apikey: key, Authorization: `Bearer ${key}` };

async function snapshot() {
  const out = { fecha: new Date().toISOString(), tablas: {}, auth: {}, multicast: {} };
  for (const t of TABLES) {
    const r = await fetch(`${url}/rest/v1/${t}?select=*`, { method: "HEAD", headers: { ...headers, Prefer: "count=exact" } });
    const range = r.headers.get("content-range") ?? "";
    out.tablas[t] = { http: r.status, filas: Number(range.split("/")[1]) };
  }
  const h = await fetch(`${url}/auth/v1/health`, { headers });
  out.auth.health = h.status;
  const s = await fetch(`${url}/auth/v1/settings`, { headers });
  const sj = s.ok ? await s.json() : {};
  out.auth.registro_desactivado = sj.disable_signup ?? null;
  out.auth.proveedores = Object.entries(sj.external ?? {}).filter(([, v]) => v === true).map(([k]) => k).sort();
  // MultiCast no debe ser visible por la API REST en ningún caso
  const m = await fetch(`${url}/rest/v1/multicast_beta_invites?select=*&limit=1`, { headers: { ...headers, "Accept-Profile": "multicast" } });
  out.multicast.rest_esquema = m.status;
  return out;
}

const arg = (k) => { const i = process.argv.indexOf(`--${k}`); return i > 0 ? process.argv[i + 1] : undefined; };
const now = await snapshot();
for (const [t, v] of Object.entries(now.tablas)) console.log(`${t.padEnd(16)} HTTP ${v.http}  filas ${Number.isNaN(v.filas) ? "?" : v.filas}`);
console.log(`auth: health ${now.auth.health}, registro desactivado: ${now.auth.registro_desactivado}, proveedores: ${now.auth.proveedores.join(", ") || "-"}`);
console.log(`multicast por REST: HTTP ${now.multicast.rest_esquema} (debe ser un error)`);

if (arg("guardar")) {
  writeFileSync(arg("guardar"), JSON.stringify(now, null, 2));
  console.log(`\nGuardado en ${arg("guardar")}`);
}
if (arg("comparar")) {
  const prev = JSON.parse(readFileSync(arg("comparar"), "utf8"));
  const fails = [];
  const notes = [];
  for (const [t, v] of Object.entries(prev.tablas)) {
    const n = now.tablas[t];
    if (!n || n.http !== v.http) fails.push(`${t}: HTTP ${v.http} → ${n?.http}`);
    else if (n.filas !== v.filas) notes.push(`${t}: ${v.filas} → ${n.filas} filas (normal si hubo actividad de usuarios)`);
  }
  if (now.auth.health !== prev.auth.health) fails.push(`auth health ${prev.auth.health} → ${now.auth.health}`);
  if (now.auth.registro_desactivado !== prev.auth.registro_desactivado) fails.push(`registro de usuarios cambió: ${prev.auth.registro_desactivado} → ${now.auth.registro_desactivado}`);
  if (JSON.stringify(now.auth.proveedores) !== JSON.stringify(prev.auth.proveedores)) fails.push("proveedores de inicio de sesión cambiaron");
  if (now.multicast.rest_esquema < 400) fails.push("¡el esquema multicast es accesible por REST!");
  notes.forEach((x) => console.log(`  nota: ${x}`));
  if (fails.length) {
    console.error(`\nREGRESIÓN:\n  ${fails.join("\n  ")}`);
    process.exit(1);
  }
  console.log("\nSin regresiones en lo comprobable desde fuera.");
}
