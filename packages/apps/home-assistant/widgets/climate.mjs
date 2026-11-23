globalThis.renderWidget = (state, size) => {
  const current = state.current_temp ?? 71;
  const target = state.target_temp ?? 70;
  const mode = state.mode || "Cooling";
  const children = [
    { type: "text", value: "CLIMATE", style: "caption", color: "muted" },
    { type: "text", value: `${current}° → ${target}°`, style: "display", color: "accent" },
    { type: "text", value: `${mode} · Living Room`, style: "body", color: "muted" },
  ];
  if (size === "3x2") {
    children.push({ type: "spacer" });
    children.push({
      type: "row",
      gap: 8,
      children: [
        { type: "button", label: "− 1°", action: "temp_down" },
        { type: "button", label: "+ 1°", action: "temp_up" },
      ],
    });
  }
  return { type: "column", gap: 4, children };
};
