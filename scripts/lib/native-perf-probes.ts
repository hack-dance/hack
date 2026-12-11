import { connect } from "node:net";

/** Only an explicit TCP refusal proves closure. Timeout and other errors are unknown. */
export function portIsClosed(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = connect({ host: "127.0.0.1", port });
    const finish = (closed: boolean) => {
      socket.destroy();
      resolve(closed);
    };
    socket.setTimeout(1000, () => finish(false));
    socket.once("connect", () => finish(false));
    socket.once("error", (error: NodeJS.ErrnoException) =>
      finish(error.code === "ECONNREFUSED")
    );
  });
}

/** Identity is installed only in the isolated copy; a fresh boot is required on restart. */
export function verifiedResponder(opts: {
  readonly status: number;
  readonly identity: string | null;
  readonly expected: string;
  readonly boot: string | null;
  readonly previousBoot?: string;
}): boolean {
  return (
    opts.status === 200 &&
    opts.identity === opts.expected &&
    Boolean(opts.boot) &&
    opts.boot !== opts.previousBoot
  );
}
