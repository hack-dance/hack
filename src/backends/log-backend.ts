import type { LokiSnapshotOutcome } from "../lib/logs.ts";
import {
  dockerComposeLogsJson,
  dockerComposeLogsPlain,
  dockerComposeLogsPretty,
} from "../ui/docker-logs.ts";
import type { LogStreamContext } from "../ui/log-stream.ts";
import {
  canReachLoki,
  type LokiLogsParams,
  lokiLogs,
  lokiSnapshot,
} from "../ui/loki-logs.ts";

export type LogBackendName = "compose" | "loki";
export type LogOutputFormat = "plain" | "pretty" | "json";

export interface ComposeLogOptions {
  readonly onUnreadableDriver?: () => Promise<number>;
  readonly composeFile: string;
  readonly cwd: string;
  readonly follow: boolean;
  readonly tail: number;
  /** Compose services to read; empty or absent reads every service. */
  readonly services?: readonly string[];
  readonly projectName?: string;
  readonly composeProject?: string;
  readonly profiles?: readonly string[];
  readonly env?: Readonly<Record<string, string>>;
  /** Passed to `docker compose logs --since/--until`. */
  readonly since?: string;
  readonly until?: string;
  readonly format: LogOutputFormat;
  readonly streamContext?: LogStreamContext;
  readonly lifecycle?: {
    readonly logPath: string;
    readonly services?: readonly string[];
    readonly composeDisabled?: boolean;
  };
}

export interface LokiLogOptions {
  readonly withinOpenStream?: boolean;
  readonly baseUrl: string;
  readonly query: string;
  readonly follow: boolean;
  readonly tail: number;
  readonly format: LogOutputFormat;
  readonly showProjectPrefix: boolean;
  readonly start?: Date;
  readonly end?: Date;
  readonly streamContext?: LogStreamContext;
  /** Follow only; see {@link LokiLogsParams.noEntriesNotice}. */
  readonly noEntriesNotice?: LokiLogsParams["noEntriesNotice"];
}

export interface LogBackend<Options> {
  readonly name: LogBackendName;
  run(opts: Options): Promise<number>;
}

export interface LogBackendAvailability {
  isAvailable(opts: { readonly baseUrl: string }): Promise<boolean>;
}

export type ComposeLogBackend = LogBackend<ComposeLogOptions>;
export type LokiLogBackend = LogBackend<LokiLogOptions> &
  LogBackendAvailability & {
    /**
     * Bounded, non-follow snapshot. With `deferEmpty`, an empty result writes
     * nothing and reports `deferred` so the caller can use another backend.
     */
    snapshot(
      opts: Omit<LokiLogOptions, "follow"> & { readonly deferEmpty: boolean }
    ): Promise<LokiSnapshotOutcome>;
  };

export const composeLogBackend: ComposeLogBackend = {
  name: "compose",
  async run(opts) {
    const run = {
      json: dockerComposeLogsJson,
      pretty: dockerComposeLogsPretty,
      plain: dockerComposeLogsPlain,
    }[opts.format];
    return await run(opts);
  },
};

export const lokiLogBackend: LokiLogBackend = {
  name: "loki",
  async isAvailable({ baseUrl }) {
    return await canReachLoki({ baseUrl });
  },
  async run(opts) {
    return await lokiLogs({
      withinOpenStream: opts.withinOpenStream,
      baseUrl: opts.baseUrl,
      query: opts.query,
      follow: opts.follow,
      tail: opts.tail,
      pretty: opts.format === "pretty",
      json: opts.format === "json" ? true : undefined,
      showProjectPrefix: opts.showProjectPrefix,
      streamContext: opts.streamContext,
      start: opts.start,
      end: opts.end,
      noEntriesNotice: opts.noEntriesNotice,
    });
  },
  async snapshot(opts) {
    return await lokiSnapshot({
      withinOpenStream: opts.withinOpenStream,
      baseUrl: opts.baseUrl,
      query: opts.query,
      follow: false,
      tail: opts.tail,
      pretty: opts.format === "pretty",
      json: opts.format === "json" ? true : undefined,
      showProjectPrefix: opts.showProjectPrefix,
      streamContext: opts.streamContext,
      start: opts.start,
      end: opts.end,
      deferEmpty: opts.deferEmpty,
    });
  },
};
