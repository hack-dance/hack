/**
 * Env fingerprints of a service that holds external secret references
 * (HACK-2882): the reference text is hashed, never the resolved value.
 * Every value and reference here is synthetic.
 */
import { expect, test } from "bun:test";
import {
  computeComposeEnvFingerprint,
  evaluateComposeServiceEnvFreshness,
  withComposeEnvReferences,
  withComposeServiceEnvFingerprints,
} from "../src/lib/compose-env-fingerprint.ts";

const SALT = "0123456789abcdef0123456789abcdef";
const REFERENCE = "op://synthetic-vault/synthetic-item/field";

function digest(
  env: Record<string, string>,
  references?: Record<string, string>
): string {
  return computeComposeEnvFingerprint({
    salt: SALT,
    env: withComposeEnvReferences(env, references),
  });
}

test("an env set with no reference is hashed exactly as before", () => {
  const plain = computeComposeEnvFingerprint({
    salt: SALT,
    env: { A: "1", B: "2" },
  });
  // Marking with no references, or with an empty set, changes nothing.
  expect(digest({ A: "1", B: "2" })).toBe(plain);
  expect(digest({ B: "2", A: "1" }, {})).toBe(plain);
});

test("the resolved value of a reference never enters the digest", () => {
  const references = { TOKEN: REFERENCE };
  // At `up` the value is present; at `exec` it is left out; after the value
  // changed in the provider it is different. One digest for all three.
  const atUp = digest({ A: "1", TOKEN: "resolved-value" }, references);
  const atExec = digest({ A: "1" }, references);
  const rotated = digest({ A: "1", TOKEN: "another-value" }, references);
  expect(atExec).toBe(atUp);
  expect(rotated).toBe(atUp);
});

test("the reference text, the names and the ordinary values all count", () => {
  const base = digest({ A: "1" }, { TOKEN: REFERENCE });
  expect(digest({ A: "2" }, { TOKEN: REFERENCE })).not.toBe(base);
  expect(digest({ A: "1" }, { OTHER: REFERENCE })).not.toBe(base);
  expect(
    digest({ A: "1" }, { TOKEN: "op://synthetic-vault/other-item/field" })
  ).not.toBe(base);
  expect(digest({ A: "1", B: "2" }, { TOKEN: REFERENCE })).not.toBe(base);
});

test("a reference and an ordinary value with the same text are different", () => {
  // The first reference of a service changes its digest once.
  const asValue = digest({ TOKEN: REFERENCE });
  const asReference = digest({}, { TOKEN: REFERENCE });
  expect(asReference).not.toBe(asValue);
  // And a tagged set never collides with an untagged one built to look alike.
  expect(digest({ A: "1" }, { TOKEN: REFERENCE })).not.toBe(
    digest({ A: "1", TOKEN: REFERENCE })
  );
});

test("each service's format follows its own env set, in one record", () => {
  const withReference = withComposeEnvReferences(
    { SHARED: "x", TOKEN: "resolved-value" },
    { TOKEN: REFERENCE }
  );
  const ordinary = { SHARED: "x" };
  const record = withComposeServiceEnvFingerprints({
    existing: undefined,
    services: ["api", "web"],
    envByService: { api: withReference, web: ordinary },
    createSalt: () => SALT,
  });
  // The service without a reference is unchanged by its neighbour's.
  expect(record.services.web).toBe(
    computeComposeEnvFingerprint({ salt: SALT, env: { SHARED: "x" } })
  );
  expect(
    evaluateComposeServiceEnvFreshness({
      record,
      service: "web",
      currentEnv: { SHARED: "x" },
    })
  ).toBe("unchanged");
  // The one with a reference compares without the value.
  expect(
    evaluateComposeServiceEnvFreshness({
      record,
      service: "api",
      currentEnv: withComposeEnvReferences(
        { SHARED: "x" },
        { TOKEN: REFERENCE }
      ),
    })
  ).toBe("unchanged");
  // Removing its last reference reports a change.
  expect(
    evaluateComposeServiceEnvFreshness({
      record,
      service: "api",
      currentEnv: { SHARED: "x" },
    })
  ).toBe("changed");
});
