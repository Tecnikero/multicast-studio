#!/usr/bin/env node
// Claves Ed25519 de las AUTORIZACIONES de la beta (distintas de las de actualizaciones).
// Node 18+, sin dependencias. Nada sale del equipo.
//
//   node tools/beta-keys.mjs generar <carpeta>              crea clave-privada.hex / clave-publica.hex
//   node tools/beta-keys.mjs respaldar <carpeta> <archivo>  copia cifrada con contraseña (scrypt + AES-256-GCM)
//   node tools/beta-keys.mjs verificar <archivo> [carpeta]  descifra y comprueba (no escribe nada)
//   node tools/beta-keys.mjs restaurar <archivo> <carpeta>  recupera las claves desde la copia
//   node tools/beta-keys.mjs huella <carpeta>               huella de la clave pública
//   node tools/beta-keys.mjs configurar-app <carpeta> <ref> rellena assets/beta_access.json (solo clave PÚBLICA)
//
// La contraseña se pide por teclado (o MCS_BACKUP_PASSPHRASE, solo para pruebas automáticas).
import { createPrivateKey, createPublicKey, generateKeyPairSync, randomBytes, scryptSync, createCipheriv, createDecipheriv, createHash, sign, verify } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { execFileSync } from "node:child_process";
import readline from "node:readline";

const SCRYPT = { N: 1 << 17, r: 8, p: 1, maxmem: 256 * 1024 * 1024 };
const b64u = (s) => Buffer.from(s.replace(/-/g, "+").replace(/_/g, "/"), "base64");
const fingerprint = (pubHex) => createHash("sha256").update(Buffer.from(pubHex, "hex")).digest("hex").slice(0, 16).replace(/(.{4})(?!$)/g, "$1-");
const die = (m) => { console.error(m); process.exit(2); };

function pubFromSeed(seedHex) {
  const pkcs8 = Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), Buffer.from(seedHex, "hex")]);
  const key = createPrivateKey({ key: pkcs8, format: "der", type: "pkcs8" });
  const pub = b64u(createPublicKey(key).export({ format: "jwk" }).x).toString("hex");
  // prueba de firma: la pareja funciona
  const msg = randomBytes(32);
  if (!verify(null, msg, createPublicKey(key), sign(null, msg, key))) die("La clave no firma correctamente.");
  return pub;
}

function readKeys(dir) {
  const seed = readFileSync(join(dir, "clave-privada.hex"), "utf8").trim();
  const pub = readFileSync(join(dir, "clave-publica.hex"), "utf8").trim();
  if (!/^[0-9a-f]{64}$/.test(seed) || !/^[0-9a-f]{64}$/.test(pub)) die("Formato de clave no válido.");
  if (pubFromSeed(seed) !== pub) die("La clave pública no corresponde a la privada.");
  return { seed, pub };
}

function restrictAcl(file) {
  if (process.platform !== "win32") return;
  try {
    execFileSync("icacls", [file, "/inheritance:r", "/grant:r", `${process.env.USERNAME}:F`], { stdio: "ignore" });
  } catch {
    console.warn(`Aviso: no se pudieron restringir los permisos de ${file}.`);
  }
}

function ask(q, hidden = true) {
  if (process.env.MCS_BACKUP_PASSPHRASE) return Promise.resolve(process.env.MCS_BACKUP_PASSPHRASE);
  return new Promise((res) => {
    const rl = readline.createInterface({ input: process.stdin, output: process.stdout, terminal: true });
    if (hidden) rl._writeToOutput = (s) => { if (s.includes(q)) process.stdout.write(s); };
    rl.question(q, (a) => { rl.close(); if (hidden) process.stdout.write("\n"); res(a); });
  });
}

const [cmd, a1, a2] = process.argv.slice(2);
switch (cmd) {
  case "generar": {
    if (!a1) die("uso: generar <carpeta>");
    const dir = resolve(a1);
    if (existsSync(join(dir, "clave-privada.hex"))) die(`Ya existe ${join(dir, "clave-privada.hex")}: no se sobrescribe.`);
    if (dir.toLowerCase().includes("multicast-rs")) die("No generes las claves dentro del repositorio.");
    mkdirSync(dir, { recursive: true });
    const { privateKey } = generateKeyPairSync("ed25519");
    const jwk = privateKey.export({ format: "jwk" });
    const seed = b64u(jwk.d).toString("hex");
    const pub = b64u(jwk.x).toString("hex");
    writeFileSync(join(dir, "clave-privada.hex"), seed, { mode: 0o600 });
    writeFileSync(join(dir, "clave-publica.hex"), pub);
    restrictAcl(join(dir, "clave-privada.hex"));
    console.log(`Claves de autorizaciones creadas en ${dir}`);
    console.log(`Huella de la clave pública: ${fingerprint(pub)}`);
    console.log("Siguiente paso obligatorio: node tools/beta-keys.mjs respaldar <carpeta> <archivo>");
    break;
  }
  case "huella": {
    console.log(fingerprint(readKeys(resolve(a1)).pub));
    break;
  }
  case "respaldar": {
    if (!a1 || !a2) die("uso: respaldar <carpeta> <archivo>");
    const { seed, pub } = readKeys(resolve(a1));
    const p1 = await ask("Contraseña de la copia (mín. 14 caracteres): ");
    if (p1.length < 14) die("Contraseña demasiado corta.");
    const p2 = await ask("Repite la contraseña: ");
    if (p1 !== p2) die("Las contraseñas no coinciden.");
    const salt = randomBytes(16), iv = randomBytes(12);
    const key = scryptSync(p1, salt, 32, SCRYPT);
    const c = createCipheriv("aes-256-gcm", key, iv);
    c.setAAD(Buffer.from(pub, "hex"));
    const ct = Buffer.concat([c.update(Buffer.from(seed, "hex")), c.final()]);
    const out = { formato: "multicast-beta-license-key-backup", v: 1, kdf: "scrypt", N: SCRYPT.N, r: SCRYPT.r, p: SCRYPT.p, salt: salt.toString("hex"), iv: iv.toString("hex"), tag: c.getAuthTag().toString("hex"), cifrado: ct.toString("hex"), clave_publica: pub, huella: fingerprint(pub), creado: new Date().toISOString() };
    if (existsSync(a2)) die(`Ya existe ${a2}: no se sobrescribe.`);
    writeFileSync(a2, JSON.stringify(out, null, 2));
    console.log(`Copia cifrada escrita en ${resolve(a2)} (huella ${out.huella}).`);
    console.log("Comprueba que se puede descifrar: node tools/beta-keys.mjs verificar <archivo> <carpeta>");
    break;
  }
  case "verificar":
  case "restaurar": {
    if (!a1 || (cmd === "restaurar" && !a2)) die(`uso: ${cmd} <archivo> ${cmd === "restaurar" ? "<carpeta>" : "[carpeta]"}`);
    const b = JSON.parse(readFileSync(a1, "utf8"));
    if (b.formato !== "multicast-beta-license-key-backup" || b.v !== 1) die("No es una copia de claves de la beta.");
    const pass = await ask("Contraseña de la copia: ");
    const key = scryptSync(pass, Buffer.from(b.salt, "hex"), 32, { N: b.N, r: b.r, p: b.p, maxmem: SCRYPT.maxmem });
    const d = createDecipheriv("aes-256-gcm", key, Buffer.from(b.iv, "hex"));
    d.setAAD(Buffer.from(b.clave_publica, "hex"));
    d.setAuthTag(Buffer.from(b.tag, "hex"));
    let seed;
    try { seed = Buffer.concat([d.update(Buffer.from(b.cifrado, "hex")), d.final()]).toString("hex"); } catch { die("Contraseña incorrecta o copia dañada."); }
    if (pubFromSeed(seed) !== b.clave_publica) die("La copia no corresponde a su clave pública.");
    if (cmd === "verificar") {
      if (a2) {
        const k = readKeys(resolve(a2));
        if (k.seed !== seed) die("La copia NO coincide con las claves de esa carpeta.");
        console.log("La copia coincide con las claves de la carpeta.");
      }
      console.log(`Copia válida. Huella ${b.huella}.`);
    } else {
      const dir = resolve(a2);
      if (existsSync(join(dir, "clave-privada.hex"))) die(`Ya existe ${join(dir, "clave-privada.hex")}: no se sobrescribe.`);
      mkdirSync(dir, { recursive: true });
      writeFileSync(join(dir, "clave-privada.hex"), seed, { mode: 0o600 });
      writeFileSync(join(dir, "clave-publica.hex"), b.clave_publica);
      restrictAcl(join(dir, "clave-privada.hex"));
      console.log(`Claves restauradas en ${dir} (huella ${b.huella}).`);
    }
    break;
  }
  case "configurar-app": {
    if (!a1 || !a2) die("uso: configurar-app <carpeta> <ref del proyecto>");
    if (!/^[a-z0-9]{20}$/.test(a2)) die("El ref del proyecto son 20 caracteres [a-z0-9] (Settings → General).");
    const { pub } = readKeys(resolve(a1));
    const file = new URL("../assets/beta_access.json", import.meta.url);
    const cfg = JSON.parse(readFileSync(file, "utf8"));
    cfg.endpoint = `https://${a2}.supabase.co/functions/v1/multicast-beta-activate`;
    cfg.license_pubkey = pub;
    writeFileSync(file, JSON.stringify(cfg, null, 2) + "\n");
    console.log(`assets/beta_access.json configurado (huella ${fingerprint(pub)}). Recompila la app.`);
    break;
  }
  default:
    die("uso: generar | respaldar | verificar | restaurar | huella | configurar-app (ver cabecera del archivo)");
}
