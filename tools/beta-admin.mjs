#!/usr/bin/env node
// Administración de invitaciones de la beta de MultiCast Studio (Node 18+, sin dependencias).
// Habla con la Edge Function multicast-beta-admin iniciando sesión con un usuario de Supabase
// Auth que esté en public.multicast_beta_admins. NO usa ni necesita la clave service_role.
//
//   set MCS_SUPABASE_URL=https://<ref>.supabase.co
//   set MCS_SUPABASE_PUBLISHABLE_KEY=<clave sb_publishable_… del proyecto>   (pública)
//   set MCS_ADMIN_EMAIL=<correo del administrador>
//   node tools/beta-admin.mjs create --label "Tester 1" --max 1 --expires 2027-03-31 --count 1
//   node tools/beta-admin.mjs list
//   node tools/beta-admin.mjs activations [invite_id]
//   node tools/beta-admin.mjs revoke <invite_id>
//   node tools/beta-admin.mjs revoke-activation <activation_id> [--free]
//   node tools/beta-admin.mjs set-max <invite_id> <n>
// La contraseña se pide por teclado (no se muestra ni se guarda).

import readline from "node:readline";

const url = process.env.MCS_SUPABASE_URL?.replace(/\/$/, "");
const anon = process.env.MCS_SUPABASE_PUBLISHABLE_KEY ?? process.env.MCS_SUPABASE_ANON_KEY;
if (!url || !anon || !url.startsWith("https://")) {
  console.error("Faltan MCS_SUPABASE_URL (https) o MCS_SUPABASE_PUBLISHABLE_KEY.");
  process.exit(2);
}

function askHidden(q) {
  return new Promise((res) => {
    const rl = readline.createInterface({ input: process.stdin, output: process.stdout, terminal: true });
    rl._writeToOutput = (s) => { if (s.includes(q)) process.stdout.write(s); };
    rl.question(q, (a) => { rl.close(); process.stdout.write("\n"); res(a); });
  });
}

async function token() {
  if (process.env.MCS_ADMIN_TOKEN) return process.env.MCS_ADMIN_TOKEN;
  const email = process.env.MCS_ADMIN_EMAIL;
  if (!email) throw new Error("Define MCS_ADMIN_EMAIL (o MCS_ADMIN_TOKEN).");
  const password = await askHidden("Contraseña de administrador: ");
  const r = await fetch(`${url}/auth/v1/token?grant_type=password`, {
    method: "POST",
    headers: { apikey: anon, "Content-Type": "application/json" },
    body: JSON.stringify({ email, password }),
  });
  if (!r.ok) throw new Error(`No se pudo iniciar sesión (HTTP ${r.status}).`);
  return (await r.json()).access_token;
}

async function call(body) {
  const r = await fetch(`${url}/functions/v1/multicast-beta-admin`, {
    method: "POST",
    headers: { apikey: anon, Authorization: `Bearer ${await token()}`, "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const j = await r.json().catch(() => ({}));
  if (!r.ok || j.ok === false) throw new Error(`Error ${r.status}: ${j.error ?? "desconocido"}`);
  return j;
}

const [cmd, ...rest] = process.argv.slice(2);
const opt = (k, d) => { const i = rest.indexOf(`--${k}`); return i >= 0 ? rest[i + 1] : d; };
try {
  switch (cmd) {
    case "create": {
      const j = await call({ action: "create", label: opt("label", null), max_activations: Number(opt("max", 1)), expires_at: opt("expires", null), count: Number(opt("count", 1)) });
      console.log("Códigos creados (se muestran SOLO ahora; entrégalos por un canal privado):");
      for (const i of j.invites) console.log(`  ${i.code}   id ${i.id}   plazas ${i.max_activations}   caduca ${i.expires_at ?? "nunca"}`);
      break;
    }
    case "list":
      console.table((await call({ action: "list_invites" })).invites.map((i) => ({ id: i.id, etiqueta: i.label, estado: i.status, usadas: `${i.activation_count}/${i.max_activations}`, activas: i.active_installations, caduca: i.expires_at ?? "-" })));
      break;
    case "activations":
      console.table((await call({ action: "list_activations", invite_id: rest[0] })).activations.map((a) => ({ id: a.id, invitacion: a.invite_label, instalacion: a.installation, version: a.client_version, activada: a.activated_at, ultima: a.last_validation_at, revocada: a.revoked_at ?? "-" })));
      break;
    case "revoke":
      console.log((await call({ action: "revoke_invite", invite_id: rest[0] })).ok ? "Invitación revocada." : "No encontrada.");
      break;
    case "revoke-activation":
      console.log((await call({ action: "revoke_activation", activation_id: rest[0], free_slot: rest.includes("--free") })).ok ? "Activación revocada." : "No encontrada o ya revocada.");
      break;
    case "set-max":
      console.log((await call({ action: "set_max", invite_id: rest[0], max_activations: Number(rest[1]) })).ok ? "Plazas actualizadas." : "No se pudo (¿menos plazas que activaciones?).");
      break;
    default:
      console.log("Uso: create | list | activations [invite_id] | revoke <id> | revoke-activation <id> [--free] | set-max <id> <n>");
  }
} catch (e) {
  console.error(e.message);
  process.exit(1);
}
