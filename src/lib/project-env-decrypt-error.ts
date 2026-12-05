import { ClosedCliError } from "./cli-result.ts";

/** The fixed, value-free text every failed secure-value open throws. */
export const INVALID_SECURE_ENV_VALUE_MESSAGE = "Invalid secure env value.";

/**
 * What to check when a secure value does not open. Fixed and value-free like
 * the message: it names where keys come from, never a key or a value.
 */
export const INVALID_SECURE_ENV_VALUE_HINT =
  "A secret in this project's env does not decrypt with the key in use. Check that HACK_ENV_SECRET_KEY (or --key-env/--key-file) or .hack.secret.key holds this project's key; a value written under another key, or edited by hand, fails the same way.";

/**
 * A secure env value did not open: wrong key, a value of the other key
 * generation, or a malformed or tampered value; all give the same error
 * (HACK-2938). It is a closed refusal, so the CLI prints the message and the
 * hint without a stack trace.
 */
export class ProjectEnvValueDecryptError extends ClosedCliError {
  readonly hint = INVALID_SECURE_ENV_VALUE_HINT;
  constructor() {
    super(INVALID_SECURE_ENV_VALUE_MESSAGE);
    this.name = "ProjectEnvValueDecryptError";
  }
}
