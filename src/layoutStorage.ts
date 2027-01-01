/** Reads a window layout setting, also if it was saved before the product was renamed. */
export function readLayoutSetting(name: string): string | null {
  try {
    const storage = window.localStorage;
    return storage?.getItem(`wackops.${name}`) ?? storage?.getItem(`isakoso.${name}`) ?? null;
  } catch {
    return null;
  }
}
