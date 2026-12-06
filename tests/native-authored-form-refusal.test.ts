import { expect, test } from "bun:test";
import { nativeAuthoredFormRefusal } from "../src/lib/native-authored-command.ts";
import {
  NATIVE_AUTHORED_FORM_REFUSED_NO_WORK,
  type NativeAuthoredForm,
  nativeAuthoredFormRefusalMessage,
} from "../src/lib/native-authored-form-refusal.ts";

/**
 * HACK-3003: a refused native-format request on the native engine names the
 * flag or form it does not take.
 */

const NOT_YET =
  "not supported for a native-format project on the native engine yet";

const rows: readonly {
  readonly form: NativeAuthoredForm;
  readonly says: string;
}[] = [
  // One flag, as typed.
  {
    form: { operation: "down", overlay: "staging" },
    says: `hack down: --env is ${NOT_YET}.`,
  },
  {
    form: { operation: "down", recover: true, profiles: [] },
    says: `hack down --recover: --profile is ${NOT_YET}.`,
  },
  {
    form: { operation: "ps", profiles: ["jobs"] },
    says: `hack ps: --profile is ${NOT_YET}.`,
  },
  {
    form: { operation: "up", recover: true },
    says: `hack up: --recover is ${NOT_YET}.`,
  },
  {
    form: {
      operation: "run",
      service: "web",
      command: ["true"],
      json: true,
    },
    says: `hack run: --json is ${NOT_YET}.`,
  },
  {
    form: { operation: "logs", service: "web", logFormat: "pretty" },
    says: `hack logs: --pretty is ${NOT_YET}.`,
  },
  // Several flags are listed together.
  {
    form: { operation: "down", profiles: ["jobs"], overlay: null },
    says: `hack down: --profile and --env are ${NOT_YET}.`,
  },
  {
    form: {
      operation: "exec",
      service: "web",
      command: ["true"],
      profiles: [],
      overlay: "staging",
      recover: true,
    },
    says: `hack exec: --recover, --profile and --env are ${NOT_YET}.`,
  },
  // An option the caller cannot name.
  {
    form: { operation: "down", unsupportedOptions: true },
    says: `hack down: an option given here is ${NOT_YET}.`,
  },
  // Forms.
  {
    form: { operation: "up", services: ["web"] },
    says: `hack up: chosen services are ${NOT_YET}. Run hack up for the whole project.`,
  },
  {
    form: { operation: "restart", services: ["web", "db"] },
    says: `hack restart: chosen services are ${NOT_YET}. Run hack restart for the whole project.`,
  },
  {
    form: { operation: "down", services: [] },
    says: `hack down: it acts on the whole project; a service or a command is ${NOT_YET}.`,
  },
  {
    form: { operation: "ps", service: "web" },
    says: `hack ps: it acts on the whole project; a service or a command is ${NOT_YET}.`,
  },
  {
    form: { operation: "logs" },
    says: "hack logs: it needs one service, as in hack logs <service>.",
  },
  {
    form: { operation: "logs", service: "web", tail: 5000, follow: false },
    says: "hack logs: the service name is not valid, or --tail is outside 1 to 1000 (0 to 1000 with --follow).",
  },
  {
    form: { operation: "exec", service: "web" },
    says: "hack exec: it needs one service and a command, as in hack exec <service> -- <command>, and --workdir must be an absolute path.",
  },
  {
    form: {
      operation: "run",
      service: "web",
      command: ["true"],
      workdir: "relative",
    },
    says: "hack run: it needs one service and a command, as in hack run <service> -- <command>, and --workdir must be an absolute path.",
  },
];

test.each(rows)("$form is refused on macOS with: $says", ({ form, says }) => {
  const message = nativeAuthoredFormRefusalMessage(form, "darwin");
  expect(message).toBe(`${says} ${NATIVE_AUTHORED_FORM_REFUSED_NO_WORK}`);
  // The dispatch's own form checks refuse the same form, with this sentence.
  const refusal = nativeAuthoredFormRefusal(
    { cwd: "/authored-form", ...form },
    "darwin"
  );
  expect(refusal?.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
  expect(refusal?.message).toBe(message);
  expect(message).not.toContain("Native authored execution requires");
  expect(message).not.toContain("\n");
});

test("off macOS every form is refused for the platform, whatever its flags", () => {
  const forms: readonly NativeAuthoredForm[] = [
    ...rows.map((row) => row.form),
    { operation: "up" },
    { operation: "down", json: true },
  ];
  for (const form of forms) {
    const command =
      form.operation === "down" && form.recover
        ? "down --recover"
        : form.operation;
    const message = nativeAuthoredFormRefusalMessage(form, "linux");
    expect(message).toBe(
      `hack ${command}: a native-format project runs on the native engine on macOS only. ${NATIVE_AUTHORED_FORM_REFUSED_NO_WORK}`
    );
    expect(
      nativeAuthoredFormRefusal({ cwd: "/authored-form", ...form }, "linux")
        ?.message
    ).toBe(message);
  }
});

test("a combination the wording cannot name is still one sentence about the form", () => {
  // The form checks refuse a log format on a one-off run; no flag of `hack
  // run` produces it.
  const form = {
    operation: "run",
    service: "web",
    command: ["true"],
    logFormat: "json",
  } satisfies NativeAuthoredForm;
  expect(nativeAuthoredFormRefusalMessage(form, "darwin")).toBe(
    `hack run: this form is ${NOT_YET}. ${NATIVE_AUTHORED_FORM_REFUSED_NO_WORK}`
  );
});

test("down --json and down --recover --json pass macOS's form checks", () => {
  for (const form of [
    { operation: "down", json: true },
    { operation: "down", recover: true, json: true },
  ] as const) {
    expect(
      nativeAuthoredFormRefusal({ cwd: "/authored-form", ...form }, "darwin")
    ).toBeNull();
  }
  // `up --json` reaches the owner through the launcher, without the flag.
  expect(
    nativeAuthoredFormRefusal(
      { cwd: "/authored-form", operation: "up", json: true },
      "darwin"
    )?.message
  ).toStartWith(`hack up: --json is ${NOT_YET}.`);
});
