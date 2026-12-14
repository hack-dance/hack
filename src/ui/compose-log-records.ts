/**
 * The `hack.logs.v1` records of `docker compose logs` output.
 *
 * One writer serves every caller that turns Compose log lines into the JSON
 * stream, so a Compose-format project and a native-format project on the
 * Compose backend write the same record for the same container output. See
 * docs/reference/logs-json.md.
 */
import type { OutputSink } from "../lib/output-sink.ts";
import { createStructuredLogGrouper } from "./log-group.ts";
import {
  type LogJsonEntry,
  parseComposeLogLine,
  writeJsonLogLine,
} from "./log-json.ts";
import {
  buildLogStreamEndEvent,
  buildLogStreamLogEvent,
  buildLogStreamStartEvent,
  type LogStreamContext,
  writeLogStreamEvent,
} from "./log-stream.ts";

export type ComposeLogStreamName = "stdout" | "stderr";

export type ComposeLogRecordWriter = {
  /**
   * The `start` line. Written once; a later call does nothing. Every other
   * method writes it first when it is still missing, so `start` is always the
   * first line of the stream.
   */
  start(): void;
  /** One line of `docker compose logs` output, without its newline. */
  line(stream: ComposeLogStreamName, line: string): void;
  /**
   * The text a stream held when it ended without a newline. Its entry carries
   * `partial: true`.
   */
  partialLine(stream: ComposeLogStreamName, line: string): void;
  /** An entry from another source, such as the lifecycle log. */
  entry(entry: LogJsonEntry): void;
  /** Write the lines the stream's grouper still holds. Call when it ends. */
  flush(stream: ComposeLogStreamName): void;
  /**
   * The `end` line of a stream that finished: `eof` for exit status 0,
   * `exit:<n>` otherwise. An interrupted stream gets no `end` line; its
   * caller does not call this.
   */
  end(exitCode: number): void;
};

/**
 * Without a stream context the writer emits bare entries, one per line, and no
 * `start` or `end` line.
 */
export function createComposeLogRecordWriter(opts: {
  /** The Compose project: stripped from container names, and each entry's `project`. */
  readonly projectName?: string;
  readonly streamContext?: LogStreamContext;
}): ComposeLogRecordWriter {
  const { projectName, streamContext } = opts;
  let started = false;
  const start = () => {
    if (started) {
      return;
    }
    started = true;
    if (streamContext) {
      writeLogStreamEvent({
        event: buildLogStreamStartEvent({ context: streamContext }),
      });
    }
  };
  const entry = (value: LogJsonEntry) => {
    start();
    if (streamContext) {
      writeLogStreamEvent({
        event: buildLogStreamLogEvent({
          context: streamContext,
          entry: value,
        }),
      });
      return;
    }
    writeJsonLogLine(value);
  };
  const grouper = (stream: ComposeLogStreamName) =>
    createStructuredLogGrouper({
      write: (text) => {
        for (const line of text.split("\n")) {
          if (line.trim().length > 0) {
            entry(parseComposeLogLine({ line, stream, projectName }));
          }
        }
      },
    });
  const groupers = { stdout: grouper("stdout"), stderr: grouper("stderr") };
  return {
    start,
    entry,
    line: (stream, line) => groupers[stream].handleLine(line),
    partialLine: (stream, line) => {
      groupers[stream].flush();
      if (line.trim().length > 0) {
        entry({
          ...parseComposeLogLine({ line, stream, projectName }),
          partial: true,
        });
      }
    },
    flush: (stream) => groupers[stream].flush(),
    end: (exitCode) => {
      start();
      if (streamContext) {
        writeLogStreamEvent({
          event: buildLogStreamEndEvent({
            context: streamContext,
            reason: exitCode === 0 ? "eof" : `exit:${exitCode}`,
          }),
        });
      }
    },
  };
}

/**
 * Feeds a child's stdout and stderr chunks to `writer` line by line. The two
 * streams are split separately, so their partial lines never mix. A record is
 * written only for a whole line; the text a stream still holds when it ends
 * becomes one `partial` entry.
 */
export function composeLogRecordSink(
  writer: ComposeLogRecordWriter
): OutputSink {
  const streams = {
    stdout: { decoder: new TextDecoder(), pending: "" },
    stderr: { decoder: new TextDecoder(), pending: "" },
  };
  const withoutCarriageReturn = (line: string) =>
    line.endsWith("\r") ? line.slice(0, -1) : line;
  return {
    write(chunk, stream) {
      const state = streams[stream];
      state.pending += state.decoder.decode(chunk, { stream: true });
      for (;;) {
        const index = state.pending.indexOf("\n");
        if (index === -1) {
          break;
        }
        const line = state.pending.slice(0, index);
        state.pending = state.pending.slice(index + 1);
        writer.line(stream, withoutCarriageReturn(line));
      }
    },
    end(stream) {
      const state = streams[stream];
      const rest = state.pending + state.decoder.decode();
      state.pending = "";
      if (rest.length > 0) {
        writer.partialLine(stream, withoutCarriageReturn(rest));
      }
      writer.flush(stream);
    },
  };
}
