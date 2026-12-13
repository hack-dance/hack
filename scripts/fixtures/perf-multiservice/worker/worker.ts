import { connect } from "node:net";

const redisHost = process.env.REDIS_HOST ?? "cache";
const redisPort = Number(process.env.REDIS_PORT ?? "6379");

function touchHeartbeat(): Promise<void> {
  return new Promise((resolve) => {
    const socket = connect({ host: redisHost, port: redisPort });
    let settled = false;
    const finish = (): void => {
      if (!settled) {
        settled = true;
        socket.destroy();
        resolve();
      }
    };
    socket.setTimeout(1500, finish);
    socket.on("error", finish);
    socket.on("connect", () => {
      const stamp = String(Date.now());
      socket.write(
        `*3\r\n$3\r\nSET\r\n$16\r\nworker:heartbeat\r\n$${stamp.length}\r\n${stamp}\r\n`
      );
    });
    socket.on("data", finish);
  });
}

let stopping = false;
for (const sig of ["SIGINT", "SIGTERM"] as const) {
  process.on(sig, () => {
    stopping = true;
    process.exit(0);
  });
}

await touchHeartbeat();
console.log("worker ready");
while (!stopping) {
  await Bun.sleep(10_000);
  if (!stopping) {
    await touchHeartbeat();
  }
}
