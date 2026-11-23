globalThis.renderWidget = (state, size) => {
  const time = state.time || "10:42";
  const date = state.date || "Mon, Nov 23";
  const next = state.next_event || "OS Sync · 2:00 PM";
  const children = [
    { type: "text", value: time, style: "display", color: "primary" },
    { type: "text", value: `${date} · Next: ${next}`, style: "body", color: "muted" },
  ];
  if (size === "3x2") {
    children.push({ type: "spacer" });
    children.push({ type: "text", value: "4:30 PM · Hardware Bring-Up", style: "caption", color: "accent" });
    children.push({ type: "text", value: "6:00 PM · Drive Home", style: "caption", color: "muted" });
  }
  return { type: "column", gap: 4, children };
};
