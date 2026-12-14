import { expect, test } from "bun:test";
import {
  NATIVE_GRAPH_IMAGE_NOT_LOADED,
  nativeAuthoredStartCause,
  nativeAuthoredStartCauseOf,
} from "../src/backends/native-authored-start-cause.ts";
import { nativeBridgeCapacityGuidance } from "../src/backends/native-runtime-client.ts";

const CONTENT_ID = `sha256:${"a".repeat(64)}`;
const RESOLVED = `sha256:${"b".repeat(64)}`;
const NOT_LOADED =
  "The image of this service is not loaded in the native VM; nothing of the service was created.";

test("HACK-3012: an image the native VM does not hold is named with the service and what to do", () => {
  // A content ID cannot be pulled: the configuration has to name the image.
  expect(
    nativeAuthoredStartCause({
      failure: {
        nativeCode: NATIVE_GRAPH_IMAGE_NOT_LOADED,
        nativeMessage: NOT_LOADED,
        nativeService: "web",
      },
      plan: { services: { web: { image: CONTENT_ID } } },
    })
  ).toEqual({
    code: "graph_image_not_loaded",
    service: "web",
    image: CONTENT_ID,
    reason: `Service web: image ${CONTENT_ID} is not loaded in the native VM, and an image named by its content ID cannot be pulled. Name the image by tag or as name@sha256:<digest> in the project configuration; the start then pulls it.`,
  });
  // A tag this start resolved left the VM between the lookup and the start.
  expect(
    nativeAuthoredStartCause({
      failure: {
        nativeCode: NATIVE_GRAPH_IMAGE_NOT_LOADED,
        nativeMessage: NOT_LOADED,
        nativeService: "seed",
      },
      plan: { services: {}, jobs: { seed: { image: "busybox:1.37.0" } } },
      pins: { "busybox:1.37.0": RESOLVED },
    })
  ).toEqual({
    code: "graph_image_not_loaded",
    service: "seed",
    image: "busybox:1.37.0",
    reason: `Service seed: image busybox:1.37.0 (resolved to ${RESOLVED}) is no longer loaded in the native VM. Run the command again: a start pulls an image that is not in the native VM.`,
  });
  // The same without a recorded resolution.
  expect(
    nativeAuthoredStartCause({
      failure: {
        nativeCode: NATIVE_GRAPH_IMAGE_NOT_LOADED,
        nativeService: "web",
      },
      plan: { services: { web: { image: "busybox:1.37.0" } } },
    })?.reason
  ).toBe(
    "Service web: image busybox:1.37.0 is no longer loaded in the native VM. Run the command again: a start pulls an image that is not in the native VM."
  );
});

test("HACK-3012: an image the plan does not name keeps the runtime's sentence, and nothing is repeated that is not an image reference", () => {
  for (const plan of [
    undefined,
    {},
    { services: { api: { image: CONTENT_ID } } },
    { services: { web: {} } },
    { services: { web: { image: 7 } } },
    { services: { web: { image: "two words" } } },
    { services: { web: { image: "x".repeat(385) } } },
  ]) {
    expect(
      nativeAuthoredStartCause({
        failure: {
          nativeCode: NATIVE_GRAPH_IMAGE_NOT_LOADED,
          nativeMessage: NOT_LOADED,
          nativeService: "web",
        },
        plan,
      })
    ).toEqual({
      code: "graph_image_not_loaded",
      service: "web",
      reason: `Service web: ${NOT_LOADED}`,
    });
  }
  // A service named like an object member is not looked up on the prototype.
  expect(
    nativeAuthoredStartCause({
      failure: {
        nativeCode: NATIVE_GRAPH_IMAGE_NOT_LOADED,
        nativeService: "constructor",
      },
      plan: { services: {} },
    })
  ).toEqual({
    code: "graph_image_not_loaded",
    service: "constructor",
    reason:
      "Service constructor: The image of this service is not loaded in the native VM.",
  });
});

test("HACK-3012: a pool without capacity for a route is named with its remedy", () => {
  const cause = nativeAuthoredStartCause({
    failure: {
      nativeCode: "bridge_unavailable",
      nativeMessage: "The pool has no application bridge capacity.",
    },
  });
  expect(cause?.code).toBe("bridge_unavailable");
  expect(cause?.service).toBeUndefined();
  expect(cause?.reason).toStartWith(
    "Runtime: The pool has no application bridge capacity. The native VM of this home was created without capacity for routes and published ports, and an existing VM is not given more. To start with fresh volumes, open a new shell in this project and run export HACK_NATIVE_HOME="
  );
  expect(cause?.reason).toEndWith("Keep the original home for its data.");
  expect(cause?.reason).not.toContain("\n");

  // Slots that are all in use keep their own remedy: stop a project.
  const used = nativeAuthoredStartCause({
    failure: {
      nativeCode: "bridge_capacity_exhausted",
      nativeMessage: "Every application bridge of the pool is in use.",
      nativeService: "web",
    },
  });
  expect(used?.reason).toStartWith(
    "Service web: Every application bridge of the pool is in use. Run "
  );
  expect(used?.reason).toEndWith(
    "in a project using the bridge sockets, then retry this command. Its data is retained."
  );
});

test("HACK-3012: the guidance for a pool without bridges is given only for that sentence", () => {
  expect(
    nativeBridgeCapacityGuidance({
      code: "bridge_unavailable",
      message: "The pool has no application bridge capacity.",
    })
  ).toContain("then hack native setup and hack up -d");
  expect(
    nativeBridgeCapacityGuidance({
      code: "native_graph_foreground",
      causeCode: "bridge_unavailable",
      message: "The pool has no application bridge capacity.",
    })
  ).toContain("was created without capacity for routes and published ports");
  for (const message of [
    undefined,
    "The application bridge is not running.",
    "Bridge ownership changed before the operation lock.",
  ]) {
    expect(
      nativeBridgeCapacityGuidance({ code: "bridge_unavailable", message })
    ).toBeUndefined();
  }
  // The larger-project sentence is unchanged.
  expect(
    nativeBridgeCapacityGuidance({
      code: "bridge_conflict",
      message:
        "Existing pool has insufficient bridge capacity. No resize or replacement was attempted.",
    })
  ).toStartWith("Stopping a project cannot increase total capacity.");
});

test("HACK-3012: any other owner failure keeps the runtime's fixed sentence, and no sentence means no cause", () => {
  expect(
    nativeAuthoredStartCause({
      failure: {
        nativeCode: "graph_port_publication",
        nativeMessage:
          "Native publishes only TCP ports; keep UDP publication on the Compose backend.",
        nativeService: "web",
      },
    })
  ).toEqual({
    code: "graph_port_publication",
    service: "web",
    reason:
      "Service web: Native publishes only TCP ports; keep UDP publication on the Compose backend.",
  });
  expect(
    nativeAuthoredStartCause({
      failure: {
        nativeCode: "native_graph_foreground",
        nativeMessage: "The run ended before it was ready.",
      },
    })
  ).toEqual({
    code: "native_graph_foreground",
    reason: "Runtime: The run ended before it was ready.",
  });
  // No owner report, no code, or a code without a sentence: no cause.
  expect(nativeAuthoredStartCause({ failure: undefined })).toBeUndefined();
  expect(
    nativeAuthoredStartCause({ failure: { nativeMessage: "A sentence." } })
  ).toBeUndefined();
  expect(
    nativeAuthoredStartCause({ failure: { nativeCode: "engine_not_found" } })
  ).toBeUndefined();
  // The owner ends a start its frontend stopped with this code; the frontend
  // reports that itself (a Ctrl-C, the deadline, an unanswered route).
  expect(
    nativeAuthoredStartCause({
      failure: {
        nativeCode: "native_graph_canceled",
        nativeMessage: "The start was canceled.",
        nativeService: "web",
      },
    })
  ).toBeUndefined();
});

test("HACK-3547: a verified deadline explains a silent stop without replacing a specific cause", () => {
  for (const nativeCode of [undefined, "native_graph_canceled"]) {
    const cause = nativeAuthoredStartCause({
      failure: { nativeCode, startupTimedOut: true },
    });
    expect(cause?.code).toBe("native_startup_timeout");
    expect(cause?.reason).toContain("native.startTimeoutSeconds");
    expect(cause?.reason).toContain("HACK_COMPOSE_STARTUP_TIMEOUT_MS");
    expect(nativeAuthoredStartCauseOf(cause)).toEqual(cause);
    expect(
      nativeAuthoredStartCause({ failure: { nativeCode } })
    ).toBeUndefined();
  }
  expect(
    nativeAuthoredStartCause({
      failure: {
        nativeCode: "native_graph_foreground",
        nativeMessage: "The runtime stopped.",
        startupTimedOut: true,
      },
    })
  ).toEqual({
    code: "native_graph_foreground",
    reason: "Runtime: The runtime stopped.",
  });
});

test("HACK-3012: only the closed cause shape is kept", () => {
  const cause = {
    code: "graph_image_not_loaded",
    service: "web",
    image: "busybox:1.37.0",
    reason: "Service web: image busybox:1.37.0 is no longer loaded.",
  };
  expect(nativeAuthoredStartCauseOf(cause)).toEqual(cause);
  expect(
    nativeAuthoredStartCauseOf({ code: "bridge_unavailable", reason: "Why." })
  ).toEqual({ code: "bridge_unavailable", reason: "Why." });
  for (const value of [
    undefined,
    null,
    "graph_image_not_loaded",
    [],
    {},
    { code: "graph_image_not_loaded" },
    { reason: "Why." },
    { ...cause, code: "Not-A-Code" },
    { ...cause, code: "x".repeat(65) },
    { ...cause, service: "two words" },
    { ...cause, service: "" },
    { ...cause, image: "two words" },
    { ...cause, image: "x".repeat(385) },
    { ...cause, reason: "" },
    { ...cause, reason: "two\nlines" },
    { ...cause, reason: "escape \u001b[2J" },
    { ...cause, reason: "x".repeat(4097) },
    { ...cause, reason: 7 },
    { ...cause, extra: "x" },
  ]) {
    expect(nativeAuthoredStartCauseOf(value)).toBeUndefined();
  }
});
