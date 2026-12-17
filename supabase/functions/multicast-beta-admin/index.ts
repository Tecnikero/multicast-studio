// Edge Function de administración. Solo usuarios de Supabase Auth que estén en
// multicast.multicast_beta_admins: el JWT del usuario se valida en el código contra el servicio de
// Auth (verify_jwt = false, porque la comprobación de la pasarela no entiende las claves nuevas).
// Base de datos: rol dedicado multicast_beta_api (MCS_DB_URL), nunca la clave secreta del proyecto.
import postgres from "npm:postgres@3.4.7";
import { authGetUser, ed25519Signer, handleAdmin, projectKeys, sqlRpc } from "../_shared/multicast_beta.ts";

const env = (k: string) => Deno.env.get(k) ?? "";
const sql = postgres(env("MCS_DB_URL"), { prepare: false, max: 2, idle_timeout: 20, connect_timeout: 10 });
const deps = {
  rpc: sqlRpc((text, params) => sql.unsafe(text, params as never[])),
  signer: await ed25519Signer(env("MCS_LICENSE_SEED_HEX"), env("MCS_LICENSE_PUBKEY_HEX")),
  // clave publicable (pública): solo para preguntar a Auth de quién es el token
  getUser: authGetUser(env("SUPABASE_URL"), projectKeys((k) => Deno.env.get(k)).publishable),
};

Deno.serve((req) => handleAdmin(req, deps));
