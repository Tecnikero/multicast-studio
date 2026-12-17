// Edge Function pública de activación de la beta (verify_jwt = false: el cliente no lleva claves).
// Secretos necesarios: MCS_LICENSE_SEED_HEX, MCS_LICENSE_PUBKEY_HEX (par Ed25519 de autorizaciones).
// SUPABASE_URL y SUPABASE_SERVICE_ROLE_KEY los aporta Supabase al ejecutar la función.
import { ed25519Signer, handleActivate, restRpc } from "../_shared/multicast_beta.ts";

const env = (k: string) => Deno.env.get(k) ?? "";
const deps = {
  rpc: restRpc(env("SUPABASE_URL"), env("SUPABASE_SERVICE_ROLE_KEY")),
  signer: await ed25519Signer(env("MCS_LICENSE_SEED_HEX"), env("MCS_LICENSE_PUBKEY_HEX")),
};

Deno.serve((req) => handleActivate(req, deps));
