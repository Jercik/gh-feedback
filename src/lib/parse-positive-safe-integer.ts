export function parsePositiveSafeInteger(value: string): number | undefined {
  const number = Number(value);
  return /^[1-9]\d*$/u.test(value) && Number.isSafeInteger(number) ? number : undefined;
}
