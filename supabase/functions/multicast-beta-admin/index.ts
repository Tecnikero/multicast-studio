// Edge Function de administración. Solo usuarios de Supabase Auth que estén en
// public.multicast_beta_admins: el JWT del usuario se valida en el código contra el servicio de
// Auth (verify_jwt = false, porque la comprobación de la pasarela no entiende las claves nuevas).
// Nunca expone la clave secreta al cliente.
import { authGetUser, ed25519Signer, handleAdmin, projectKeys, restRpc } from "../_shared/multicast_beta.ts";

const env = (k: string) => Deno.env.get(k) ?? "";
const keys = projectKeys((k) => Deno.env.get(k));
const deps = {
  rpc: restRpc(env("SUPABASE_URL"), keys.secret),
  signer: await ed25519Signer(env("MCS_LICENSE_SEED_HEX"), env("MCS_LICENSE_PUBKEY_HEX")),
  getUser: authGetUser(env("SUPABASE_URL"), keys.publishable),
};

Deno.serve((req) => handleAdmin(req, deps));
