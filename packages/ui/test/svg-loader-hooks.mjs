const SVG = /\.svg(\?react|\?url)?$/;
// Vite bundles a stylesheet a module imports (KaTeX's, with the lazily loaded
// math engine); in plain Node it is an empty module. `?inline` asks for the
// stylesheet's text (the embed's shadow-root CSS), so it is an empty string.
const CSS = /\.css(\?inline)?$/;
// Vite takes a package's `module` build; Node takes `main`, which for xterm is a
// CommonJS bundle whose named exports it cannot see.
const XTERM = /^@xterm\/([a-z-]+)$/;
export async function resolve(specifier, context, next) {
  if (SVG.test(specifier)) {
    return { url: `orq-svg:${specifier}`, shortCircuit: true };
  }
  if (CSS.test(specifier)) {
    return { url: `orq-css:${specifier}`, shortCircuit: true };
  }
  const xterm = XTERM.exec(specifier);
  if (xterm) {
    return next(`${specifier}/lib/${xterm[1]}.mjs`, context);
  }
  return next(specifier, context);
}
export async function load(url, context, next) {
  if (url.startsWith("orq-css:")) {
    const inline = url.endsWith("?inline");
    return { format: "module", shortCircuit: true, source: inline ? 'export default "";\n' : "export default {};\n" };
  }
  if (url.startsWith("orq-svg:")) {
    return {
      format: "module",
      shortCircuit: true,
      source:
        "export default function SvgStub() { return null; }\n" +
        "export const ReactComponent = SvgStub;\n"
    };
  }
  return next(url, context);
}
