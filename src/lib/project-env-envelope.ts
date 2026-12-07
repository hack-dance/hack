/**
 * Project env encryption, envelope v2 (HACK-2878).
 *
 * A value is `v2:<salt>:<tag>:<ciphertext>` with standard padded base64
 * fields. Each encryption draws a fresh 32-byte salt and derives a one-use
 * AES-256-GCM key and nonce from the project master key:
 *
 *   context = encode("hack.env.value.v2", layer id, layer, scope, name)
 *   okm     = HKDF-SHA-512(ikm = master, salt, info = context, L = 44)
 *   key     = okm[0..32)    nonce = okm[32..44)
 *   AES-256-GCM(key, nonce, plaintext, aad = context)
 *
 * The master key is only ever HKDF input. The context binds a value to the
 * layer file it lives in, its scope and its variable name, in both the
 * derivation and the associated data, so a value moved anywhere else fails to
 * open.
 *
 * Invariants:
 * - A v2 key (`hack-env-key-v2:` + canonical base64url of 32 bytes) opens and
 *   writes v2 values only. Every other key text is a legacy key and keeps the
 *   v1 construction; this module never applies v2 to it.
 * - Every failure to open a value is one fixed, value-free error.
 * - The key-text prefix is a format, not proof of randomness.
 */
import {
  createCipheriv,
  createDecipheriv,
  hkdfSync,
  randomBytes,
} from "node:crypto";
import { ProjectEnvValueDecryptError } from "./project-env-decrypt-error.ts";

export const PROJECT_ENV_V2_KEY_PREFIX = "hack-env-key-v2:";
export const PROJECT_ENV_V2_VALUE_PREFIX = "v2";
const VALUE_DOMAIN = "hack.env.value.v2";
const MASTER_BYTES = 32;
const SALT_BYTES = 32;
const TAG_BYTES = 16;
const NONCE_BYTES = 12;
const LAYER_ID_BYTES = 16;
/** Canonical unpadded base64url lengths of 32 and 16 bytes. */
const MASTER_TEXT_LENGTH = 43;
const LAYER_ID_TEXT_LENGTH = 22;
/** Padded standard base64 lengths of a 32-byte salt and a 16-byte tag. */
const SALT_TEXT_LENGTH = 44;
const TAG_TEXT_LENGTH = 24;
const BASE64URL = /^[A-Za-z0-9_-]+$/;
const BASE64 = /^[A-Za-z0-9+/]*={0,2}$/;

/** Where a value lives. All four parts are bound into its ciphertext. */
export type ProjectEnvValueContext = {
  /** The layer file's `id`: canonical base64url of 16 bytes. */
  readonly layerId: string;
  /** The layer file's name between `hack.env.` and `.yaml`, such as `default` or `staging.local`. */
  readonly layer: string;
  /** `global`, `host` or a service name, as stored. */
  readonly scope: string;
  /** The variable name, as stored. */
  readonly name: string;
};

/**
 * - `v2`: the prefixed format this version generates.
 * - `legacy`: 43 canonical base64url characters, the form earlier versions generated.
 * - `legacy-typed`: any other text. It is hashed like any legacy key.
 */
export type ProjectEnvKeyFormat = "v2" | "legacy" | "legacy-typed";

export class ProjectEnvKeyFormatError extends Error {
  constructor() {
    super(
      "The project env key starts with hack-env-key-v2: but is not a valid v2 key. Restore the key file from where you keep it; the key is not shown."
    );
  }
}

/** The value is not well-formed Unicode. The message never shows the value. */
export class ProjectEnvValueTextError extends Error {
  constructor() {
    super(
      "Cannot store this secret: the value is not valid Unicode text (it contains an unpaired surrogate). The value is not shown."
    );
  }
}

function invalidValue(): Error {
  return new ProjectEnvValueDecryptError();
}

/** Decode unpadded base64url that re-encodes to itself and has `bytes` bytes. */
function decodeCanonicalBase64Url(text: string, bytes: number): Buffer | null {
  if (!BASE64URL.test(text)) {
    return null;
  }
  const decoded = Buffer.from(text, "base64url");
  return decoded.length === bytes && decoded.toString("base64url") === text
    ? decoded
    : null;
}

function decodeCanonicalBase64(text: string): Buffer | null {
  if (!BASE64.test(text) || text.length % 4 !== 0) {
    return null;
  }
  const decoded = Buffer.from(text, "base64");
  return decoded.toString("base64") === text ? decoded : null;
}

/** Classify trimmed key text. Throws for a malformed text with the v2 prefix. */
export function projectEnvKeyFormat(keyText: string): ProjectEnvKeyFormat {
  if (keyText.startsWith(PROJECT_ENV_V2_KEY_PREFIX)) {
    v2MasterKey(keyText);
    return "v2";
  }
  return keyText.length === MASTER_TEXT_LENGTH &&
    decodeCanonicalBase64Url(keyText, MASTER_BYTES) !== null
    ? "legacy"
    : "legacy-typed";
}

function v2MasterKey(keyText: string): Buffer {
  const master = keyText.startsWith(PROJECT_ENV_V2_KEY_PREFIX)
    ? decodeCanonicalBase64Url(
        keyText.slice(PROJECT_ENV_V2_KEY_PREFIX.length),
        MASTER_BYTES
      )
    : null;
  if (master === null) {
    throw new ProjectEnvKeyFormatError();
  }
  return master;
}

/** A new v2 key from the system random source. */
export function generateProjectEnvV2KeyText(): string {
  return `${PROJECT_ENV_V2_KEY_PREFIX}${randomBytes(MASTER_BYTES).toString("base64url")}`;
}

export function generateProjectEnvLayerId(): string {
  return randomBytes(LAYER_ID_BYTES).toString("base64url");
}

export function isProjectEnvLayerId(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length === LAYER_ID_TEXT_LENGTH &&
    decodeCanonicalBase64Url(value, LAYER_ID_BYTES) !== null
  );
}

/** Each field is a 4-byte big-endian byte length followed by the bytes. */
export function encodeProjectEnvValueContext(
  context: ProjectEnvValueContext
): Buffer {
  const layerId = decodeCanonicalBase64Url(context.layerId, LAYER_ID_BYTES);
  if (layerId === null) {
    throw invalidValue();
  }
  const fields = [
    Buffer.from(VALUE_DOMAIN, "utf8"),
    layerId,
    Buffer.from(context.layer, "utf8"),
    Buffer.from(context.scope, "utf8"),
    Buffer.from(context.name, "utf8"),
  ];
  const parts: Buffer[] = [];
  for (const field of fields) {
    const length = Buffer.alloc(4);
    length.writeUInt32BE(field.length);
    parts.push(length, field);
  }
  return Buffer.concat(parts);
}

function deriveValueKey(opts: {
  readonly master: Buffer;
  readonly salt: Buffer;
  readonly info: Buffer;
}): { readonly key: Buffer; readonly nonce: Buffer } {
  const okm = Buffer.from(
    hkdfSync(
      "sha512",
      opts.master,
      opts.salt,
      opts.info,
      MASTER_BYTES + NONCE_BYTES
    )
  );
  return {
    key: okm.subarray(0, MASTER_BYTES),
    nonce: okm.subarray(MASTER_BYTES),
  };
}

/**
 * Encrypt under a v2 key. `salt` is for known-answer tests only; production
 * callers omit it so each call draws a fresh one.
 */
export function encryptProjectEnvValueV2(opts: {
  readonly plaintext: string;
  readonly keyText: string;
  readonly context: ProjectEnvValueContext;
  readonly salt?: Buffer;
}): string {
  const master = v2MasterKey(opts.keyText);
  // UTF-8 encoding would replace an unpaired surrogate with U+FFFD, so the
  // value that came back would not be the value that was stored.
  if (!opts.plaintext.isWellFormed()) {
    throw new ProjectEnvValueTextError();
  }
  const salt = opts.salt ?? randomBytes(SALT_BYTES);
  if (salt.length !== SALT_BYTES) {
    throw invalidValue();
  }
  const info = encodeProjectEnvValueContext(opts.context);
  const { key, nonce } = deriveValueKey({ master, salt, info });
  const cipher = createCipheriv("aes-256-gcm", key, nonce, {
    authTagLength: TAG_BYTES,
  });
  cipher.setAAD(info);
  const ciphertext = Buffer.concat([
    cipher.update(opts.plaintext, "utf8"),
    cipher.final(),
  ]);
  return [
    PROJECT_ENV_V2_VALUE_PREFIX,
    salt.toString("base64"),
    cipher.getAuthTag().toString("base64"),
    ciphertext.toString("base64"),
  ].join(":");
}

/** Open a `v2:` value. Any failure is the fixed value-free error. */
export function decryptProjectEnvValueV2(opts: {
  readonly ciphertext: string;
  readonly keyText: string;
  readonly context: ProjectEnvValueContext;
  readonly maxCiphertextBytes: number;
}): string {
  const master = v2MasterKey(opts.keyText);
  const parts = opts.ciphertext.split(":");
  if (parts.length !== 4 || parts[0] !== PROJECT_ENV_V2_VALUE_PREFIX) {
    throw invalidValue();
  }
  const [, saltText = "", tagText = "", bodyText = ""] = parts;
  // Bound every field's text before decoding it.
  if (
    saltText.length !== SALT_TEXT_LENGTH ||
    tagText.length !== TAG_TEXT_LENGTH ||
    bodyText.length > Math.ceil(opts.maxCiphertextBytes / 3) * 4
  ) {
    throw invalidValue();
  }
  const salt = decodeCanonicalBase64(saltText);
  const tag = decodeCanonicalBase64(tagText);
  const body = decodeCanonicalBase64(bodyText);
  if (
    salt === null ||
    tag === null ||
    body === null ||
    salt.length !== SALT_BYTES ||
    tag.length !== TAG_BYTES ||
    body.length > opts.maxCiphertextBytes
  ) {
    throw invalidValue();
  }
  try {
    const info = encodeProjectEnvValueContext(opts.context);
    const { key, nonce } = deriveValueKey({ master, salt, info });
    const decipher = createDecipheriv("aes-256-gcm", key, nonce, {
      authTagLength: TAG_BYTES,
    });
    decipher.setAAD(info);
    decipher.setAuthTag(tag);
    const plaintext = Buffer.concat([decipher.update(body), decipher.final()]);
    // `ignoreBOM` keeps a leading U+FEFF: the value comes back byte for byte.
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(
      plaintext
    );
  } catch {
    throw invalidValue();
  }
}
