/** One POSIX single-quoted shell word: `'` becomes `'\''`. Safe for any value without NUL. */
export function shQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}
