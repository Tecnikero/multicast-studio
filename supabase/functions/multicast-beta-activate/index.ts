// Edge Function pública de activación de la beta (verify_jwt = false: el cliente no lleva claves).
// Secretos necesarios: MCS_LICENSE_SEED_HEX, MCS_LICENSE_PUBKEY_HEX (par Ed25519 de autorizaciones).
// SUPABASE_URL y las claves del proyecto (SUPABASE_SECRET_KEYS o, en proyectos antiguos,
// SUPABASE_SERVICE_ROLE_KEY) las aporta Supabase al ejecutar la función.
import { ed25519Signer, handleActivate, projectKeys, restRpc } from "../_shared/multicast_beta.ts";

const env = (k: string) => Deno.env.get(k) ?? "";
const keys = projectKeys((k) => Deno.env.get(k));
const deps = {
  rpc: restRpc(env("SUPABASE_URL"), keys.secret),
  signer: await ed25519Signer(env("MCS_LICENSE_SEED_HEX"), env("MCS_LICENSE_PUBKEY_HEX")),
};

Deno.serve((req) => handleActivate(req, deps));
