import { afterEach } from "bun:test";
import { join } from "node:path";

/** Give each file its own synthetic engine. Each GET /info still crosses the
 * production Unix transport and receives a fresh identity observation. */
export function createStorageEngineFixture() {
  const engines = new Map<
    string,
    {
      readonly server: Bun.Server<undefined>;
      readonly host: string;
      readonly reads: () => number;
      readonly setIdentity: (read: () => string) => void;
    }
  >();
  afterEach(async () => {
    await Promise.all(
      [...engines.values()].map(({ server }) => server.stop(true))
    );
    engines.clear();
  });
  return function storageEngine(root: string) {
    let selected = engines.get(root);
    if (!selected) {
      let reads = 0;
      let identity = () => "fixture-engine";
      const socket = join(root, "engine.sock");
      const server = Bun.serve({
        unix: socket,
        fetch(request) {
          if (
            request.method !== "GET" ||
            new URL(request.url).pathname !== "/info"
          ) {
            return new Response(null, { status: 404 });
          }
          reads++;
          return Response.json({ ID: identity() });
        },
      });
      selected = {
        server,
        host: `unix://${socket}`,
        reads: () => reads,
        setIdentity(read) {
          identity = read;
        },
      };
      engines.set(root, selected);
    }
    return selected;
  };
}
