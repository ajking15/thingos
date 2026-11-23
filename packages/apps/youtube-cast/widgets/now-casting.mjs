globalThis.renderWidget = (state, size) => {
  const active = Boolean(state.active);
  const title = state.title || "Ready to Cast";
  const source = state.source || "THINGCAST";
  const playing = Boolean(state.is_playing);

  if (!active) {
    return {
      type: "column",
      gap: 4,
      children: [
        { type: "text", value: "YOUTUBE & CAST", style: "caption", color: "muted" },
        { type: "text", value: "Ready to Cast", style: "title", color: "primary" },
        { type: "text", value: "Open superbird.local:8891/cast", style: "caption", color: "accent" },
      ],
    };
  }

  return {
    type: "row",
    space_between: true,
    children: [
      {
        type: "column",
        gap: 4,
        children: [
          { type: "text", value: source, style: "caption", color: "rose" },
          { type: "text", value: title, style: "title", color: "primary" },
          {
            type: "text",
            value: playing ? "▶ Casting on screen" : "❚❚ Paused",
            style: "caption",
            color: playing ? "emerald" : "muted",
          },
        ],
      },
      {
        type: "toggle",
        icon: "play",
        active: playing,
        action: "toggle_cast",
      },
    ],
  };
};
