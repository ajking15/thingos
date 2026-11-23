globalThis.renderWidget = (state, size) => ({
  type: "row",
  space_between: true,
  children: [
    {
      type: "column",
      gap: 4,
      children: [
        { type: "text", value: "HOME ASSISTANT", style: "caption", color: "muted" },
        { type: "text", value: state.room || "Living Room", style: "title", color: "primary" },
        {
          type: "text",
          value: state.on ? `Lights On · ${state.brightness || 80}%` : "Lights Off",
          style: "body",
          color: state.on ? "amber" : "muted"
        }
      ]
    },
    {
      type: "toggle",
      icon: "bulb",
      active: Boolean(state.on),
      action: "toggle_lights"
    }
  ]
});
