import { write, int, pick, bits, randomDouble, attempt } from "./lib.mjs";
const show = (n) => (Object.is(n, -0) ? "-0" : String(n));
const fixed = [0, -0, 0.5, 1.5, 2.5, -2.5, 1.005, 1.255, 10.235, 0.000001, -0.0000001, 1e20, 999999999999999900000, 1e21, 1e300, 123.456, 0.1, 0.45, 8.345, 99.995, 5e-324, NaN, Infinity, -Infinity, 1.45, 1000000000000000128];
const strings = ["", " ", "12", " 12 ", "12px", "0x1F", "0X1f", "-0x1f", "0o17", "0b101", "0b12", "0x", "1e3", "1e", "1e+", ".5", "5.", ".", "-.5", "+5", "--5", "-", "+", "1_000", "1,000", "Infinity", "-Infinity", "+Infinity", "infinity", "Infinityx", "NaN", "null", "true", "\u00a012\ufeff", "\n12\t", "12 13", "9007199254740993", "123456789012345678901234567890", "1e400", "-1e400", "0.1.2", "1e-400", "08", "010", "z", "zz", "7f", "\u00855", "١٢", "1.5e3abc", "-0", "3.0", "0x1.8", "1n", "é"];
write("num", {
  fixed: [...fixed, ...Array.from({ length: 1500 }, randomDouble)].map((n) => { const d = int(8); return [bits(n), d, n.toFixed(d), n.toFixed(0), n.toFixed(2)]; }),
  // Past 2^53 V8 prints digits a double does not hold; nothing in the daemon does that.
  radix: [...fixed, ...Array.from({ length: 1500 }, randomDouble)].filter((n) => !(Math.abs(n) >= 2 ** 53 && Number.isFinite(n))).map((n) => { const r = pick([2, 3, 8, 16, 16, 32, 36, 36]); return [bits(n), r, n.toString(r)]; }),
  round: [...fixed, -0.5, -0.4, 0.49999999999999994, 4503599627370495.5, 4503599627370497, -1.5, ...Array.from({ length: 300 }, randomDouble)].map((n) => [bits(n), show(Math.round(n)), String(n | 0), String(n >>> 0), Number.isSafeInteger(n), Number.isInteger(n)]),
  strings: strings.map((s) => [s, show(Number(s)), show(parseFloat(s)), show(parseInt(s, 10)), show(parseInt(s, 16)), show(parseInt(s)), show(parseInt(s, 8)), show(parseInt(s, 36))]),
  values: [null, true, false, 5, "7", "x", [], [3], [1, 2], ["4"], {}, [null], [[5]], "", [true]].map((v) => [v, show(Number(v)), String(v), !!v, typeof v]),
});
