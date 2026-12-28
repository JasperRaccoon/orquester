/** Reads delimited text (CSV, TSV) into a table for the file viewer. No React. */

export interface CsvTable {
  columns: { name: string; numeric: boolean }[];
  rows: string[][];
}

const DELIMITERS = [",", ";", "\t", "|"];
const NUMBER = /^[+-]?(?:(?:\d+|\d{1,3}(?:,\d{3})+)(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i;
/** Rows read to decide that a column holds numbers. */
const SAMPLE_ROWS = 200;

/** The delimiter the first line uses most, outside quotes; a comma when it has none. */
function delimiterOf(text: string): string {
  const counts = new Map(DELIMITERS.map((d) => [d, 0]));
  let quoted = false;
  for (const char of text) {
    if (char === '"') quoted = !quoted;
    else if (char === "\n" && !quoted) break;
    else if (!quoted && counts.has(char)) counts.set(char, counts.get(char)! + 1);
  }
  return DELIMITERS.reduce((best, d) => (counts.get(d)! > counts.get(best)! ? d : best), ",");
}

/** RFC 4180 records: quoted fields may hold the delimiter, line breaks and doubled quotes. */
function records(text: string, delimiter: string): string[][] {
  const out: string[][] = [];
  let row: string[] = [];
  let field = "";
  let quoted = false;
  const endRow = () => {
    row.push(field);
    field = "";
    // A blank line is no record.
    if (row.length > 1 || row[0] !== "") out.push(row);
    row = [];
  };
  for (let i = 0; i < text.length; i += 1) {
    const char = text[i]!;
    if (quoted) {
      if (char !== '"') field += char;
      else if (text[i + 1] === '"') {
        field += '"';
        i += 1;
      } else quoted = false;
    } else if (char === '"' && field === "") quoted = true;
    else if (char === delimiter) {
      row.push(field);
      field = "";
    } else if (char === "\n") endRow();
    else if (char !== "\r" || text[i + 1] !== "\n") field += char;
  }
  if (field !== "" || row.length > 0) endRow();
  return out;
}

/**
 * The first record names the columns; a row longer than it gets numbered ones.
 * `partial` says the text was cut mid-file, so its last record is not whole.
 */
export function parseCsv(text: string, partial = false): CsvTable {
  const source = text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
  const [header = [], ...rows] = records(source, delimiterOf(source));
  if (partial) rows.pop();
  const width = rows.reduce((max, row) => Math.max(max, row.length), header.length);
  const sample = rows.slice(0, SAMPLE_ROWS);
  return {
    columns: Array.from({ length: width }, (_, i) => {
      const values = sample.map((row) => row[i] ?? "").filter((value) => value !== "");
      return { name: header[i] || `Column ${i + 1}`, numeric: values.length > 0 && values.every((v) => NUMBER.test(v)) };
    }),
    rows
  };
}

/**
 * Rows ordered by one column, empty values last in both directions; the input is left as it is.
 * In a numeric column, a value that is no number ("n/a") goes after the numbers, also in both.
 */
export function sortCsvRows(rows: string[][], index: number, numeric: boolean, desc: boolean): string[][] {
  const number = (value: string) => (NUMBER.test(value) ? Number(value.replace(/,/g, "")) : null);
  return [...rows].sort((a, b) => {
    const x = a[index] ?? "";
    const y = b[index] ?? "";
    if (x === "" || y === "") return x === y ? 0 : x === "" ? 1 : -1;
    const m = numeric ? number(x) : null;
    const n = numeric ? number(y) : null;
    if ((m === null) !== (n === null)) return m === null ? 1 : -1;
    const order = m !== null && n !== null ? m - n : x.localeCompare(y, undefined, { numeric: true });
    return desc ? -order : order;
  });
}
