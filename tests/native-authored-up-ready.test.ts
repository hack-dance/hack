import { expect, test } from "bun:test";
import { nativeAuthoredRouteAddress } from "../src/backends/native-authored-graph-protocol.ts";
import { nativeAuthoredUpReadyData } from "../src/lib/native-authored-command.ts";

test.each([
  { branch: null, composeProject: "app" },
  { branch: "feature", composeProject: "app--feature" },
])("authored detached identity uses admitted app name with branch $branch", ({
  branch,
  composeProject,
}) => {
  // The checkout's basename is `checkout`; the compiler-admitted name is `app`.
  expect(
    nativeAuthoredUpReadyData({
      projectName: "app",
      branch,
      readiness: { web: "healthy", seed: "completed" },
    })
  ).toEqual({
    project: "app",
    branch,
    composeProject,
    started: ["web"],
    completed: ["seed"],
  });
});

const ROUTE = { hostnames: ["app.hack.local"], port: 3000 };

test.each([
  ["a port other than 443 is written", 8443, "https://app.hack.local:8443"],
  ["port 443 is left out", 443, "https://app.hack.local"],
])("HACK-3013: a routed run reports its route as the address: %s", (_name, httpsPort, address) => {
  expect(
    nativeAuthoredUpReadyData({
      projectName: "app",
      branch: null,
      readiness: { web: "started" },
      route: ROUTE,
      httpsPort,
    })
  ).toEqual({
    project: "app",
    branch: null,
    composeProject: "app",
    address,
    started: ["web"],
    completed: [],
  });
});

test.each([
  ["no published route", { httpsPort: 8443 }],
  ["no native HTTPS port on this machine", { route: ROUTE }],
  ["a null HTTPS port", { route: ROUTE, httpsPort: null }],
  ["a port outside the range", { route: ROUTE, httpsPort: 70_000 }],
  ["a route without a hostname", { route: { hostnames: [], port: 3000 } }],
])("HACK-3013: no address is invented with %s", (_name, routed) => {
  expect(
    nativeAuthoredUpReadyData({
      projectName: "app",
      branch: null,
      readiness: { web: "started" },
      ...routed,
    })
  ).not.toHaveProperty("address");
});

test("HACK-3013: the address is the service's route, not its container port", () => {
  expect(nativeAuthoredRouteAddress({ route: ROUTE, httpsPort: 18_443 })).toBe(
    "https://app.hack.local:18443"
  );
});
