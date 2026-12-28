import React, { useMemo } from "react";
import { encode } from "uqr";

/**
 * A QR code of `value` as SVG modules, dark on a white quiet zone of `border` modules, so phones read it on any theme.
 * `label` is its accessible name: `value` may hold a secret, so it is never used as one.
 */
export const QrCode: React.FC<{ value: string; label: string; size?: number; border?: number }> = ({
  value,
  label,
  size = 136,
  border = 2
}) => {
  const { path, modules } = useMemo(() => {
    const qr = encode(value, { ecc: "M", border });
    let d = "";
    qr.data.forEach((row, y) =>
      row.forEach((dark, x) => {
        if (dark) d += `M${x} ${y}h1v1h-1z`;
      })
    );
    return { path: d, modules: qr.size };
  }, [value, border]);
  return (
    <svg
      role="img"
      aria-label={label}
      width={size}
      height={size}
      viewBox={`0 0 ${modules} ${modules}`}
      shapeRendering="crispEdges"
      className="shrink-0 rounded-md"
    >
      <rect width={modules} height={modules} fill="#fff" />
      <path d={path} fill="#000" />
    </svg>
  );
};
