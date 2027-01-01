import type { HiddenName } from '@/types/ipc';

const PLACEHOLDER = /\[(?:IP|HOST|EMAIL)_\d+(?: of answer \d+)?\]/g;

/** Placeholders and the real values, which stay on this computer. */
export type HiddenNames = ReadonlyMap<string, string>;

/**
 * What placeholders mean in the last of these answers. Each answer has its own numbering, and the AI
 * refers to an earlier one as "[IP_1 of answer 2]".
 */
export function namesInLast(answers: HiddenName[][]): HiddenNames {
  const names = new Map<string, string>();
  answers.forEach((answer, i) => {
    for (const { placeholder, value } of answer) {
      names.set(placeholder.replace(']', ` of answer ${i + 1}]`), value);
      if (i === answers.length - 1) names.set(placeholder, value);
    }
  });
  return names;
}

/** Puts the real values into everything that is text. */
export function withRealNames<T>(content: T, names: HiddenNames): T {
  if (names.size === 0) return content;
  if (typeof content === 'string') return content.replace(PLACEHOLDER, (found) => names.get(found) ?? found) as T;
  if (Array.isArray(content)) return content.map((item) => withRealNames(item, names)) as T;
  if (content === null || typeof content !== 'object') return content;
  return Object.fromEntries(Object.entries(content).map(([key, value]) => [key, withRealNames(value, names)])) as T;
}
