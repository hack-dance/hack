import { confirm, isCancel, select, text } from "@clack/prompts";
import { canPrompt } from "../lib/interactivity.ts";

type Answer<T> =
  | { readonly ok: true; readonly value: T }
  | { readonly ok: false };

// The compatibility commands have three prompt shapes. Treat every string as
// data, never as arguments to an external command. A canceled prompt carries no
// answer, including when the suggested answer was yes.
function answer<T>(value: T | symbol): Answer<T> {
  if (isCancel(value)) {
    return { ok: false };
  }
  return { ok: true, value };
}

export async function confirmPrompt(opts: {
  readonly prompt: string;
  readonly default: boolean;
}): Promise<Answer<boolean>> {
  if (!canPrompt()) {
    return { ok: false };
  }
  return answer(
    await confirm({ message: opts.prompt, initialValue: opts.default })
  );
}

export async function textPrompt(opts: {
  readonly prompt: string;
  readonly placeholder?: string;
  readonly value?: string;
}): Promise<Answer<string>> {
  if (!canPrompt()) {
    return { ok: false };
  }
  return answer(
    await text({
      message: opts.prompt,
      placeholder: opts.placeholder,
      initialValue: opts.value,
    })
  );
}

export async function choicePrompt(opts: {
  readonly header: string;
  readonly options: readonly string[];
}): Promise<Answer<string>> {
  if (!canPrompt() || opts.options.length === 0) {
    return { ok: false };
  }
  return answer(
    await select({
      message: opts.header,
      options: opts.options.map((value) => ({ value, label: value })),
    })
  );
}
