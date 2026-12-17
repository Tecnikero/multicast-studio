// Servidor local para la prueba extremo a extremo del cliente Rust (y de la app en depuración):
// migración real en Postgres embebido + Edge Function real, en http://127.0.0.1:<puerto>.
// Crea una invitación de 2 plazas y escribe {endpoint, pubkey, code} en el archivo indicado.
//   node supabase/tests/e2e_server.mjs <salida.json>
import http from "node:http";
import { readFileSync, writeFileSync } from "node:fs";
import { generateKeyPairSync } from "node:crypto";
import { PGlite } from "@electric-sql/pglite";
import { pgcrypto } from "@electric-sql/pglite/contrib/pgcrypto";
import { ed25519Signer, handleActivate } from "../functions/_shared/multicast_beta.ts";

const out = process.argv[2];
const db = await PGlite.create({ extensions: { pgcrypto } });
await db.exec("create role anon; create role authenticated; create role service_role; create schema if not exists extensions;");
await db.exec(readFileSync(new URL("../migrations/20261216120000_multicast_beta_access.sql", import.meta.url), "utf8"));
const rpc = async (fn, args) => {
  const names = Object.keys(args);
  const sql = `select public.${fn}(${names.map((k, i) => `${k} => $${i + 1}`).join(", ")}) as r`;
  return (await db.query(sql, Object.values(args))).rows[0].r;
};
const jwk = generateKeyPairSync("ed25519").privateKey.export({ format: "jwk" });
const hex = (s) => Buffer.from(s.replace(/-/g, "+").replace(/_/g, "/"), "base64").toString("hex");
const deps = { rpc, signer: await ed25519Signer(hex(jwk.d), hex(jwk.x)) };
const inv = await rpc("multicast_beta_create_invite", { p_label: "e2e", p_max_activations: 2 });

const server = http.createServer(async (req, res) => {
  let body = "";
  for await (const c of req) body += c;
  const request = new Request(`http://127.0.0.1${req.url}`, {
    method: req.method,
    headers: { "x-forwarded-for": "127.0.0.1" },
    body: req.method === "POST" ? body : undefined,
  });
  const r = await handleActivate(request, deps);
  res.writeHead(r.status, { "content-type": "application/json" });
  res.end(await r.text());
});
server.listen(0, "127.0.0.1", () => {
  const port = server.address().port;
  const info = { endpoint: `http://127.0.0.1:${port}/functions/v1/multicast-beta-activate`, pubkey: hex(jwk.x), code: inv.code };
  writeFileSync(out, JSON.stringify(info));
  console.log("listo");
});
