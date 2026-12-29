/** One POSIX single-quoted shell word: `'` becomes `'\''`. Safe for any value without NUL. */
export function shQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

/** One POSIX shell word, quoted only when it has to be. */
export function shellWord(value: string): string {
  return /^[A-Za-z0-9_./:@%+=-]+$/.test(value) ? value : shQuote(value);
}
