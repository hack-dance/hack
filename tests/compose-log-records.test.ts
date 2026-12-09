import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import {
  composeLogRecordSink,
  createComposeLogRecordWriter,
} from "../src/ui/compose-log-records.ts";
import type { LogStreamContext } from "../src/ui/log-stream.ts";

/**
 * The shared `hack.logs.v1` writer for `docker compose logs` output
 * (HACK-3040). Both project formats on the Compose backend use it, so these
 * checks hold for either caller.
 */
const CONTEXT: LogStreamContext = {
  backend: "compose",
  project: "sample",
  follow: true,
};
const encoder = new TextEncoder();

let written: string[];
let stdout: ReturnType<typeof spyOn>;
beforeEach(() => {
  written = [];
  stdout = spyOn(process.stdout, "write").mockImplementation(((
    chunk: string | Uint8Array
  ) => {
    written.push(String(chunk));
    return true;
  }) as typeof process.stdout.write);
});
afterEach(() => {
  stdout.mockRestore();
});

/** Every write is one whole line holding one JSON object. */
function records(): Record<string, unknown>[] {
  return written.map((line) => {
    expect(line.endsWith("\n")).toBe(true);
    expect(line.indexOf("\n")).toBe(line.length - 1);
    return JSON.parse(line) as Record<string, unknown>;
  });
}

function messages(): unknown[] {
  return records()
    .filter((record) => record.type === "log")
    .map((record) => (record.entry as Record<string, unknown>).message);
}

test("start is the first line whichever method is called first, and is written once", () => {
  const writer = createComposeLogRecordWriter({
    projectName: "sample",
    streamContext: CONTEXT,
  });
  writer.line("stdout", "web-1  | 2026-01-02T03:04:05.000000000Z ready");
  writer.start();
  writer.end(0);

  expect(records().map((record) => record.type)).toEqual([
    "start",
    "log",
    "end",
  ]);
  expect(records()[0]).toMatchObject({
    schema: "hack.logs.v1",
    project: "sample",
    backend: "compose",
    follow: true,
  });
  expect(records()[1]?.entry).toEqual({
    source: "compose",
    message: "ready",
    raw: "web-1  | 2026-01-02T03:04:05.000000000Z ready",
    stream: "stdout",
    project: "sample",
    service: "web",
    instance: "1",
    timestamp: "2026-01-02T03:04:05.000000000Z",
  });
});

test.each([
  [0, "eof"],
  [1, "exit:1"],
  [124, "exit:124"],
] as const)("end after exit status %d has reason %s", (status, reason) => {
  const writer = createComposeLogRecordWriter({ streamContext: CONTEXT });
  writer.end(status);

  expect(records().at(-1)).toMatchObject({ type: "end", reason });
  expect(records().filter((record) => record.type === "end")).toHaveLength(1);
});

test("without a stream context the writer emits bare entries and no start or end", () => {
  const writer = createComposeLogRecordWriter({ projectName: "sample" });
  writer.start();
  writer.line("stderr", "web-1  | failed");
  writer.end(1);

  expect(records()).toEqual([
    {
      source: "compose",
      message: "failed",
      raw: "web-1  | failed",
      stream: "stderr",
      project: "sample",
      service: "web",
      instance: "1",
    },
  ]);
});

test("the sink writes a record only for a whole line, however the chunks are cut", () => {
  const text = "web-1  | café one\r\nweb-1  | two\nweb-1  | three\n";
  const bytes = encoder.encode(text);
  // Every cut, including the two inside the two-byte character.
  for (let cut = 0; cut <= bytes.length; cut += 1) {
    written = [];
    const sink = composeLogRecordSink(
      createComposeLogRecordWriter({ streamContext: CONTEXT })
    );
    sink.write(bytes.subarray(0, cut), "stdout");
    const whole = new TextDecoder().decode(bytes.subarray(0, cut));
    // Nothing of an unfinished line is out yet.
    expect(messages()).toHaveLength(whole.split("\n").length - 1);
    sink.write(bytes.subarray(cut), "stdout");
    sink.end?.("stdout");

    expect(messages(), `cut at ${cut}`).toEqual(["café one", "two", "three"]);
    const entries = records()
      .filter((record) => record.type === "log")
      .map((record) => record.entry as Record<string, unknown>);
    expect(entries.some((entry) => "partial" in entry)).toBe(false);
  }
});

test("stdout and stderr are split separately, so their unfinished lines never mix", () => {
  const sink = composeLogRecordSink(
    createComposeLogRecordWriter({ streamContext: CONTEXT })
  );
  sink.write(encoder.encode("web-1  | out sta"), "stdout");
  sink.write(encoder.encode("web-1  | err start, "), "stderr");
  sink.write(encoder.encode("rt, out end\n"), "stdout");
  sink.write(encoder.encode("err end\n"), "stderr");

  const entries = records()
    .filter((record) => record.type === "log")
    .map((record) => record.entry as Record<string, unknown>);
  expect(entries.map((entry) => [entry.stream, entry.message])).toEqual([
    ["stdout", "out start, out end"],
    ["stderr", "err start, err end"],
  ]);
});

test("a stream that ends inside a line gives one partial entry; an empty rest gives none", () => {
  const sink = composeLogRecordSink(
    createComposeLogRecordWriter({ streamContext: CONTEXT })
  );
  sink.write(
    encoder.encode("web-1  | whole\nweb-1  | 2026-01-02T03:04:06Z half a li"),
    "stdout"
  );
  sink.write(encoder.encode("web-1  | done\n"), "stderr");
  sink.end?.("stdout");
  sink.end?.("stderr");

  const entries = records()
    .filter((record) => record.type === "log")
    .map((record) => record.entry as Record<string, unknown>);
  expect(
    entries.map((entry) => [entry.message, entry.partial ?? false])
  ).toEqual([
    ["whole", false],
    ["done", false],
    ["half a li", true],
  ]);
  expect(entries[2]).toMatchObject({
    stream: "stdout",
    service: "web",
    timestamp: "2026-01-02T03:04:06Z",
  });
});

test("a multi-line JSON payload still held when the stream ends is written, in order", () => {
  const sink = composeLogRecordSink(
    createComposeLogRecordWriter({ streamContext: CONTEXT })
  );
  sink.write(encoder.encode('web-1  | {\nweb-1  |   "msg": "held"'), "stdout");
  expect(messages()).toEqual([]);
  sink.end?.("stdout");

  // The held first line comes out before the unfinished one.
  const entries = records()
    .filter((record) => record.type === "log")
    .map((record) => record.entry as Record<string, unknown>);
  expect(entries.map((entry) => [entry.raw, entry.partial ?? false])).toEqual([
    ["web-1  | {", false],
    ['web-1  |   "msg": "held"', true],
  ]);
});
