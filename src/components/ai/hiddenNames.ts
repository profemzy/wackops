import type { HiddenName } from '@/types/ipc';

const PLACEHOLDER = /\[(?:IP|HOST|EMAIL|USER)_\d+\]/g;

/** Puts the real values into a text of the AI. They stay on this computer. */
export function withRealNames(text: string, names: HiddenName[]): string {
  return text.replace(PLACEHOLDER, (found) => names.find((name) => name.placeholder === found)?.value ?? found);
}
