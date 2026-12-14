import { currentLauncherCommand } from "./candidate-launcher.ts";
import { HackCliError } from "./cli-result.ts";
import {
  type NativeComposeRenderError,
  type NativeComposeRenderSubject,
  nativeComposeUnsupportedReadiness,
} from "./native-compose-renderer.ts";

const READINESS_CODE = "E_COMPOSE_READINESS_UNSUPPORTED";

/** The JSON pointer of a render subject in the project file. */
function subjectPointer(subject: NativeComposeRenderSubject): string {
  const workload = `/${subject.kind === "service" ? "services" : "jobs"}/${subject.workload}`;
  return subject.field
    ? `${workload}/${subject.field.replaceAll(".", "/")}`
    : workload;
}

/** "service web" or "job seed". */
function subjectName(subject: NativeComposeRenderSubject): string {
  return `${subject.kind} ${subject.workload}`;
}

function capitalized(text: string): string {
  return `${text.charAt(0).toUpperCase()}${text.slice(1)}`;
}

/** One clause per refused readiness check, shared by `hack up` and validate. */
function readinessSentence(subject: NativeComposeRenderSubject): string {
  return `${subjectName(subject)} sets readiness.kind "${subject.value}", which the Compose backend does not run: only "exec" readiness, a command run inside the container, works there`;
}

/** The machine-readable refusal: `error.detail.native_compose_render_refusal`. */
function refusalDetail(
  code: string,
  subject: NativeComposeRenderSubject | undefined
) {
  return {
    code,
    ...(subject
      ? {
          workload: subject.workload,
          workload_kind: subject.kind,
          pointer: subjectPointer(subject),
          ...(subject.field ? { field: subject.field } : {}),
          ...(subject.value ? { value: subject.value } : {}),
        }
      : {}),
  };
}

/**
 * The `hack up`, `hack restart` or `hack run` refusal for a project the
 * Compose renderer does not support (HACK-3015). It keeps the stable code
 * `E_NATIVE_PROJECT_UNSUPPORTED` and names the renderer code and, when known,
 * the workload and field, with the pointer into the project file. An
 * unsupported readiness kind also says what works and what to run next.
 */
export function nativeComposeRenderRefusal(
  error: NativeComposeRenderError
): HackCliError {
  const subject = error.subject;
  let message: string;
  if (error.code === READINESS_CODE && subject?.value) {
    message = `${capitalized(readinessSentence(subject))}. Change ${subjectPointer({ ...subject, field: "readiness" })} to an exec check, check it with ${currentLauncherCommand(["config", "validate"])}, then run ${currentLauncherCommand(["up"])} again. No engine operation ran.`;
  } else if (subject) {
    message = `Native Compose does not yet support what ${subjectName(subject)} sets (${error.code} at ${subjectPointer(subject)}); no engine operation ran. Values omitted.`;
  } else {
    message = `Native Compose does not yet support this project (${error.code}); no engine operation ran. Values omitted.`;
  }
  return new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message,
    detail: {
      native_compose_render_refusal: refusalDetail(error.code, subject),
    },
  });
}

/**
 * What `hack config validate` reports on the Compose backend for a valid
 * file that `hack up` refuses there (HACK-3015): today, readiness kinds the
 * backend does not run. Undefined when nothing is known to be refused.
 */
export function nativeComposeStartPreview(plan: unknown):
  | {
      readonly supported: false;
      readonly code: string;
      readonly unsupported: readonly ReturnType<typeof refusalDetail>[];
      readonly message: string;
    }
  | undefined {
  const refused = nativeComposeUnsupportedReadiness(plan);
  if (refused.length === 0) {
    return;
  }
  return {
    supported: false,
    code: READINESS_CODE,
    unsupported: refused.map((subject) =>
      refusalDetail(READINESS_CODE, subject)
    ),
    message: `This project will not start on the Compose backend yet: ${refused
      .map((subject) => readinessSentence(subject))
      .join(
        "; and "
      )}. ${currentLauncherCommand(["up"])} refuses it with E_NATIVE_PROJECT_UNSUPPORTED (${READINESS_CODE}).`,
  };
}
