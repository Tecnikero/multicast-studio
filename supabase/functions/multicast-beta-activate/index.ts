// Edge Function pública de activación de la beta (verify_jwt = false: el cliente no lleva claves).
// Secretos: MCS_LICENSE_SEED_HEX, MCS_LICENSE_PUBKEY_HEX (par Ed25519 de autorizaciones) y
// MCS_DB_URL (conexión del rol dedicado multicast_beta_api por el pooler en modo transacción).
// No usa la clave secreta del proyecto: en el proyecto compartido con TecniLauncher, esta función
// solo puede ejecutar las funciones del esquema `multicast`.
import postgres from "npm:postgres@3.4.7";
import { ed25519Signer, handleActivate, sqlRpc } from "../_shared/multicast_beta.ts";

const env = (k: string) => Deno.env.get(k) ?? "";
// prepare: false -> compatible con el pooler en modo transacción (puerto 6543)
const sql = postgres(env("MCS_DB_URL"), { prepare: false, max: 3, idle_timeout: 20, connect_timeout: 10 });
const deps = {
  rpc: sqlRpc((text, params) => sql.unsafe(text, params as never[])),
  signer: await ed25519Signer(env("MCS_LICENSE_SEED_HEX"), env("MCS_LICENSE_PUBKEY_HEX")),
};

Deno.serve((req) => handleActivate(req, deps));
