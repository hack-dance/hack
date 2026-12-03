import { expect, test } from "bun:test";

import { formatDockerComposeLogLineForTests } from "../src/ui/docker-logs.ts";

function stripAnsi(text: string): string {
  return text.replaceAll(/\u001b\[[0-9;]*m/g, "");
}

test("pretty log formats JSON payload with service prefix", () => {
  const out = formatDockerComposeLogLineForTests({
    line: 'caddy-1  | 2025-12-30T03:30:48.866961464Z {"level":"info","msg":"hello","foo":1}',
    stream: "stdout",
  });
  const plain = stripAnsi(out);
  expect(plain).toContain("[03:30:48.866] [INFO] [caddy-1] hello");
  expect(plain).toContain("foo=1");
});

test("pretty log formats non-JSON payload", () => {
  const out = formatDockerComposeLogLineForTests({
    line: "api  | 2025-12-30T03:30:48.000Z plain text",
    stream: "stdout",
  });
  const plain = stripAnsi(out);
  expect(plain).toBe("[03:30:48.000] [api] plain text");
});

test("stderr stream forces ERROR level", () => {
  const out = formatDockerComposeLogLineForTests({
    line: "api  | 2025-12-30T03:30:48Z boom",
    stream: "stderr",
  });
  const plain = stripAnsi(out);
  expect(plain.startsWith("[03:30:48] [ERROR] [api] boom")).toBe(true);
});

test("pretty log supports pino numeric levels", () => {
  const out = formatDockerComposeLogLineForTests({
    line: 'api  | 2025-12-30T03:30:48.866Z {"level":30,"msg":"hello","foo":1}',
    stream: "stdout",
  });
  const plain = stripAnsi(out);
  expect(plain).toContain("[03:30:48.866] [INFO] [api] hello");
  expect(plain).toContain("foo=1");
});

test("pretty log reads the level and message of a logfmt line", () => {
  const out = formatDockerComposeLogLineForTests({
    line: 'worker  | 2025-12-30T03:30:48.000Z time=2025-12-30T03:30:48Z level=warning msg="queue is slow" depth=42',
    stream: "stdout",
  });
  expect(stripAnsi(out)).toBe(
    "[03:30:48.000] [WARN] [worker] queue is slow depth=42"
  );
});

test("pretty log keeps a logfmt line without a message key, minus its level", () => {
  const out = formatDockerComposeLogLineForTests({
    line: "db  | 2025-12-30T03:30:48.000Z lvl=error conn=closed retries=3",
    stream: "stdout",
  });
  expect(stripAnsi(out)).toBe(
    "[03:30:48.000] [ERROR] [db] conn=closed retries=3"
  );
});

test("pretty log reads a leading plain-text level word", () => {
  const cases: [string, string][] = [
    ["ERROR: payment failed", "[ERROR] [api] payment failed"],
    ["[warn] cache miss", "[WARN] [api] cache miss"],
    ["INFO listening on :3000", "[INFO] [api] listening on :3000"],
    ["DEBUG - tick", "[DEBUG] [api] tick"],
    // The message keeps its own leading punctuation.
    [
      "ERROR: -42 returned by upstream",
      "[ERROR] [api] -42 returned by upstream",
    ],
    ["[warn] --insecure was supplied", "[WARN] [api] --insecure was supplied"],
    ["INFO: ::1 accepted connection", "[INFO] [api] ::1 accepted connection"],
  ];
  for (const [payload, expected] of cases) {
    const out = formatDockerComposeLogLineForTests({
      line: `api  | ${payload}`,
      stream: "stdout",
    });
    expect(stripAnsi(out)).toBe(expected);
  }
});

test("pretty log leaves ordinary text alone", () => {
  for (const payload of [
    "Information about the build",
    "errors=0 warnings=0",
    "Debugger listening",
  ]) {
    const out = formatDockerComposeLogLineForTests({
      line: `api  | ${payload}`,
      stream: "stdout",
    });
    expect(stripAnsi(out)).toBe(`[api] ${payload}`);
  }
});

test("pretty log parses a long line without '=' in linear time", () => {
  // Service output is untrusted: an unanchored key regex rescans from every
  // character (quadratic; about 44 s for this line). The tokenizer reads
  // each character once.
  const word = "a".repeat(200_000);
  const started = performance.now();
  for (const payload of [word, `level=warn ${word}`, `${word} level=error`]) {
    const out = formatDockerComposeLogLineForTests({
      line: `api  | ${payload}`,
      stream: "stdout",
    });
    expect(stripAnsi(out)).toContain(word);
  }
  expect(performance.now() - started).toBeLessThan(2000);
});

test("pretty log reads quoted logfmt values with spaces and escapes", () => {
  const out = formatDockerComposeLogLineForTests({
    line: 'api  | level=error msg="bad \\"input\\" here" user="a b"',
    stream: "stdout",
  });
  expect(stripAnsi(out)).toBe('[ERROR] [api] bad "input" here user=a b');
});

test("pretty log keeps logfmt parsing bounded on huge or key-heavy lines", () => {
  // Over the logfmt limit: shown as plain text, not parsed into pairs.
  const huge = `level=error ${"x=x ".repeat(1_000_000)}`;
  const hugeOut = stripAnsi(
    formatDockerComposeLogLineForTests({
      line: `api  | ${huge}`,
      stream: "stdout",
    })
  );
  expect(hugeOut.startsWith("[api] level=error x=x")).toBe(true);
  // Within the limit, only the first 64 distinct keys become fields.
  const keys = Array.from({ length: 200 }, (_, i) => `k${i}=v`).join(" ");
  const out = stripAnsi(
    formatDockerComposeLogLineForTests({
      line: `api  | level=warn msg=busy ${keys}`,
      stream: "stdout",
    })
  );
  expect(out.startsWith("[WARN] [api] busy k0=v")).toBe(true);
  expect(out).toContain("k61=v");
  expect(out).not.toContain("k62=v");
});
