// Lógica común de las Edge Functions de la beta de MultiCast Studio.
// Sin dependencias externas ni APIs exclusivas de Deno: se prueba en Node con un Postgres
// embebido (supabase/tests). Nunca registrar códigos, identificadores de instalación ni
// autorizaciones: solo mensajes genéricos.

export type Rpc = (fn: string, args: Record<string, unknown>) => Promise<unknown>;

export interface Signer {
  sign(data: Uint8Array): Promise<Uint8Array>;
}

export interface Deps {
  rpc: Rpc;
  signer: Signer;
  now?: () => Date;
  /** Validez de cada autorización (días). */
  licenseDays?: number;
  /** A partir de cuándo el cliente intenta renovarla (días). */
  renewDays?: number;
  /** Límites por hora: por IP y por instalación. */
  ipPerHour?: number;
  installPerHour?: number;
}

export interface AdminDeps extends Deps {
  /** Devuelve el id del usuario de Supabase Auth dueño del token, o null. */
  getUser: (token: string) => Promise<string | null>;
}

const enc = new TextEncoder();
const HEX64 = /^[0-9a-f]{64}$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

export function toHex(b: Uint8Array): string {
  return Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
}

function fromHex(h: string): Uint8Array {
  const out = new Uint8Array(h.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(h.slice(i * 2, i * 2 + 2), 16);
  return out;
}

function b64url(b: Uint8Array): string {
  let s = "";
  for (const x of b) s += String.fromCharCode(x);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export async function sha256Hex(text: string): Promise<string> {
  return toHex(new Uint8Array(await crypto.subtle.digest("SHA-256", enc.encode(text))));
}

/** Firmante Ed25519 a partir de la semilla privada (32 bytes hex) y la clave pública. */
export async function ed25519Signer(seedHex: string, pubHex: string): Promise<Signer> {
  if (!HEX64.test(seedHex) || !HEX64.test(pubHex)) throw new Error("clave de firma mal configurada");
  const key = await crypto.subtle.importKey(
    "jwk",
    { kty: "OKP", crv: "Ed25519", d: b64url(fromHex(seedHex)), x: b64url(fromHex(pubHex)) },
    { name: "Ed25519" },
    false,
    ["sign"],
  );
  return {
    async sign(data: Uint8Array) {
      return new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, key, data));
    },
  };
}

/** Claves del proyecto que Supabase inyecta en las funciones. Prefiere las nuevas
 *  (`SUPABASE_SECRET_KEYS` / `SUPABASE_PUBLISHABLE_KEYS`, JSON por nombre) y recurre a las
 *  heredadas (`SUPABASE_SERVICE_ROLE_KEY` / `SUPABASE_ANON_KEY`) si el proyecto aún las tiene. */
export function projectKeys(get: (k: string) => string | undefined, name = "default") {
  const pick = (json: string | undefined, legacy: string | undefined) => {
    try {
      const v = json ? JSON.parse(json)?.[name] : undefined;
      if (typeof v === "string" && v) return v;
    } catch { /* formato inesperado: usar la heredada */ }
    return legacy ?? "";
  };
  return {
    secret: pick(get("SUPABASE_SECRET_KEYS"), get("SUPABASE_SERVICE_ROLE_KEY")),
    publishable: pick(get("SUPABASE_PUBLISHABLE_KEYS"), get("SUPABASE_ANON_KEY")),
  };
}

/** Cabeceras de una clave de proyecto: las nuevas (`sb_…`) no son JWT y solo van en `apikey`;
 *  enviarlas también como `Authorization: Bearer` hace que la pasarela responda «Invalid JWT». */
export function keyHeaders(key: string): Record<string, string> {
  return key.startsWith("eyJ") ? { apikey: key, Authorization: `Bearer ${key}` } : { apikey: key };
}

/** Funciones SQL que pueden llamar las Edge Functions (el rol multicast_beta_api solo tiene EXECUTE en estas). */
export const SQL_FUNCTIONS = new Set([
  "multicast_beta_rate_hit", "multicast_beta_activate", "multicast_beta_renew", "multicast_beta_is_admin",
  "multicast_beta_create_invite", "multicast_beta_list_invites", "multicast_beta_list_activations",
  "multicast_beta_revoke_invite", "multicast_beta_revoke_activation", "multicast_beta_set_max",
]);

/** Ejecuta `select multicast.<fn>(arg => $1, ...)` con una conexión directa a Postgres del rol
 *  dedicado multicast_beta_api (no service_role: sin acceso a tablas de TecniLauncher ni a la API REST).
 *  `query(texto, parámetros)` devuelve filas; en la Edge Function es postgres.js (`sql.unsafe`). */
export function sqlRpc(query: (text: string, params: unknown[]) => Promise<Array<Record<string, unknown>>>): Rpc {
  return async (fn, args) => {
    if (!SQL_FUNCTIONS.has(fn)) throw new Error(`función no permitida: ${fn}`);
    const names = Object.keys(args);
    if (!names.every((n) => /^p_[a-z_]+$/.test(n))) throw new Error("argumento no válido");
    const text = `select multicast.${fn}(${names.map((n, i) => `${n} => $${i + 1}`).join(", ")}) as r`;
    const rows = await query(text, names.map((n) => (args as Record<string, unknown>)[n] ?? null));
    return rows[0]?.r;
  };
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" },
  });
}

const fail = (status: number, error: string) => json(status, { ok: false, error });

async function readBody(req: Request): Promise<Record<string, unknown> | null> {
  if (req.method !== "POST") return null;
  const text = await req.text();
  if (text.length > 4096) return null;
  try {
    const v = JSON.parse(text);
    return v && typeof v === "object" && !Array.isArray(v) ? v : null;
  } catch {
    return null;
  }
}

function clientIp(req: Request): string {
  return (req.headers.get("x-forwarded-for") ?? "").split(",")[0].trim() || req.headers.get("cf-connecting-ip") || "desconocida";
}

async function rateOk(deps: Deps, key: string, max: number): Promise<boolean> {
  return (await deps.rpc("multicast_beta_rate_hit", { p_key: key, p_max: max, p_window_secs: 3600 })) === true;
}

/** Autorización firmada: sobre {datos, firma} como el de las actualizaciones. */
export async function issueLicense(deps: Deps, activationId: string, installHash: string) {
  const now = Math.floor((deps.now?.() ?? new Date()).getTime() / 1000);
  const day = 86400;
  const payload = {
    v: 1,
    id: crypto.randomUUID(),
    activation: activationId,
    install: installHash,
    product: "multicast-studio",
    scope: "beta",
    iat: now,
    renew_after: now + (deps.renewDays ?? 7) * day,
    exp: now + (deps.licenseDays ?? 30) * day,
  };
  const datos = JSON.stringify(payload);
  const firma = toHex(await deps.signer.sign(enc.encode(datos)));
  return { license: { datos, firma }, expires_at: payload.exp };
}

/**
 * multicast-beta-activate (pública, sin JWT).
 * Entrada JSON: {action: "ping"} | {action: "activate", code, installation_id, client_version}
 *             | {action: "renew", activation_id, installation_id, client_version}
 * installation_id: 32 bytes aleatorios en hex creados por el cliente (se guarda solo su hash).
 */
export async function handleActivate(req: Request, deps: Deps): Promise<Response> {
  const body = await readBody(req);
  if (!body) return fail(400, "bad_request");
  const action = body.action;
  if (action === "ping") return json(200, { ok: true, service: "multicast-beta" });
  if (action !== "activate" && action !== "renew") return fail(400, "bad_request");

  const installId = typeof body.installation_id === "string" ? body.installation_id.toLowerCase() : "";
  if (!HEX64.test(installId)) return fail(400, "bad_request");
  const version = typeof body.client_version === "string" ? body.client_version.slice(0, 40) : null;
  try {
    const installHash = await sha256Hex(`mcs-install-v1:${installId}`);
    const ipKey = `ip:${await sha256Hex(clientIp(req))}`;
    if (!(await rateOk(deps, ipKey, deps.ipPerHour ?? 30)) || !(await rateOk(deps, `inst:${installHash}`, deps.installPerHour ?? 12))) {
      return fail(429, "rate_limited");
    }
    if (action === "activate") {
      const code = typeof body.code === "string" ? body.code : "";
      if (code.length < 10 || code.length > 64) return json(200, { ok: false, error: "invalid_code" });
      const r = (await deps.rpc("multicast_beta_activate", { p_code: code, p_installation_hash: installHash, p_client_version: version })) as {
        status: string;
        activation_id?: string;
      };
      if (r?.status === "ok" && r.activation_id) {
        return json(200, { ok: true, ...(await issueLicense(deps, r.activation_id, installHash)) });
      }
      const map: Record<string, string> = { invalid: "invalid_code", expired: "expired", full: "full" };
      return json(200, { ok: false, error: map[r?.status] ?? "invalid_code" });
    }
    const activationId = typeof body.activation_id === "string" ? body.activation_id.toLowerCase() : "";
    if (!UUID.test(activationId)) return fail(400, "bad_request");
    const r = (await deps.rpc("multicast_beta_renew", { p_activation_id: activationId, p_installation_hash: installHash, p_client_version: version })) as {
      status: string;
    };
    if (r?.status === "ok") return json(200, { ok: true, ...(await issueLicense(deps, activationId, installHash)) });
    return json(200, { ok: false, error: "revoked" });
  } catch (_e) {
    console.error("multicast-beta-activate: fallo interno");
    return fail(503, "unavailable");
  }
}

/**
 * multicast-beta-admin (requiere JWT de un usuario de Supabase Auth incluido en multicast_beta_admins).
 * Acciones: create, list_invites, list_activations, revoke_invite, revoke_activation, set_max.
 */
export async function handleAdmin(req: Request, deps: AdminDeps): Promise<Response> {
  const token = (req.headers.get("authorization") ?? "").replace(/^Bearer\s*/i, "").trim();
  if (!token) return fail(401, "unauthorized");
  let userId: string | null;
  try {
    userId = await deps.getUser(token);
    if (!userId || !(await deps.rpc("multicast_beta_is_admin", { p_user_id: userId }))) return fail(403, "forbidden");
    if (!(await rateOk(deps, `admin:${userId}`, 300))) return fail(429, "rate_limited");
  } catch {
    return fail(503, "unavailable");
  }
  const b = await readBody(req);
  if (!b) return fail(400, "bad_request");
  const uuidArg = (k: string) => (typeof b[k] === "string" && UUID.test(b[k] as string) ? (b[k] as string) : null);
  try {
    switch (b.action) {
      case "create": {
        const count = Math.min(Math.max(Number(b.count ?? 1) | 0, 1), 50);
        const max = Math.min(Math.max(Number(b.max_activations ?? 1) | 0, 1), 1000);
        const expires = typeof b.expires_at === "string" && !isNaN(Date.parse(b.expires_at)) ? new Date(b.expires_at).toISOString() : null;
        const label = typeof b.label === "string" ? b.label.slice(0, 200) : null;
        const out = [];
        for (let i = 0; i < count; i++) {
          out.push(await deps.rpc("multicast_beta_create_invite", { p_label: label, p_max_activations: max, p_expires_at: expires, p_created_by: userId }));
        }
        return json(200, { ok: true, invites: out });
      }
      case "list_invites":
        return json(200, { ok: true, invites: await deps.rpc("multicast_beta_list_invites", {}) });
      case "list_activations":
        return json(200, { ok: true, activations: await deps.rpc("multicast_beta_list_activations", { p_invite_id: uuidArg("invite_id") }) });
      case "revoke_invite": {
        const id = uuidArg("invite_id");
        if (!id) return fail(400, "bad_request");
        return json(200, { ok: (await deps.rpc("multicast_beta_revoke_invite", { p_invite_id: id })) === true });
      }
      case "revoke_activation": {
        const id = uuidArg("activation_id");
        if (!id) return fail(400, "bad_request");
        return json(200, { ok: (await deps.rpc("multicast_beta_revoke_activation", { p_activation_id: id, p_free_slot: b.free_slot === true })) === true });
      }
      case "set_max": {
        const id = uuidArg("invite_id");
        const max = Number(b.max_activations) | 0;
        if (!id || max < 1 || max > 1000) return fail(400, "bad_request");
        return json(200, { ok: (await deps.rpc("multicast_beta_set_max", { p_invite_id: id, p_max: max })) === true });
      }
      default:
        return fail(400, "bad_request");
    }
  } catch {
    console.error("multicast-beta-admin: fallo interno");
    return fail(503, "unavailable");
  }
}

/** Usuario dueño de un JWT de Supabase Auth (lo valida el propio servicio de Auth). */
export function authGetUser(url: string, apiKey: string) {
  return async (token: string): Promise<string | null> => {
    const r = await fetch(`${url}/auth/v1/user`, { headers: { apikey: apiKey, Authorization: `Bearer ${token}` } });
    if (!r.ok) return null;
    const u = await r.json();
    return typeof u?.id === "string" ? u.id : null;
  };
}
