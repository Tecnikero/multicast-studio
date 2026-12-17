// Edge Function de administración (verify_jwt = true). Solo usuarios de Supabase Auth que estén
// en public.multicast_beta_admins. Nunca expone service_role al cliente.
import { authGetUser, ed25519Signer, handleAdmin, restRpc } from "../_shared/multicast_beta.ts";

const env = (k: string) => Deno.env.get(k) ?? "";
const deps = {
  rpc: restRpc(env("SUPABASE_URL"), env("SUPABASE_SERVICE_ROLE_KEY")),
  signer: await ed25519Signer(env("MCS_LICENSE_SEED_HEX"), env("MCS_LICENSE_PUBKEY_HEX")),
  getUser: authGetUser(env("SUPABASE_URL"), env("SUPABASE_ANON_KEY")),
};

Deno.serve((req) => handleAdmin(req, deps));
