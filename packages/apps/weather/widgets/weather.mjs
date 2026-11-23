globalThis.renderWidget = (state, size) => {
  const temp = state.temp ?? 72;
  const condition = state.condition || "Partly Cloudy";
  const city = state.city || "West Palm Beach";
  const high = state.high ?? 78;
  const low = state.low ?? 64;

  const children = [
    { type: "text", value: `${temp}°`, style: "display", color: "primary" },
    { type: "text", value: `${condition} · ${city}`, style: "body", color: "muted" },
  ];
  if (size === "3x2") {
    children.push({ type: "spacer" });
    children.push({
      type: "row",
      space_between: true,
      children: [
        { type: "text", value: `H: ${high}°  L: ${low}°`, style: "caption", color: "accent" },
        { type: "text", value: "UV 4 · Wind 8 mph", style: "caption", color: "muted" },
      ],
    });
  }
  return { type: "column", gap: 4, children };
};
