// Theme and accent, shared by the main window and the tray panel.
//
// The choice is kept on <html> as data-theme ("dark" or "light"; absent means
// follow Windows) and data-accent (see the accent palettes in styles.css). It
// is also cached in localStorage so a window paints in the right colours from
// its first frame, before the settings arrive from Rust.
//
// The Flow chart and the file map draw with the fixed amber token --accent,
// which no accent choice touches; only the interface uses --ui-accent.
const Theme = (() => {
  const KEY = "downlite.look";
  const THEMES = ["system", "dark", "light"];
  const ACCENTS = ["amber", "blue", "green", "violet", "rose", "teal"];
  const root = document.documentElement;
  let current = { theme: "system", accent: "amber" };

  function set(theme, accent) {
    theme = THEMES.includes(theme) ? theme : "system";
    accent = ACCENTS.includes(accent) ? accent : "amber";
    current = { theme, accent };
    if (theme === "system") delete root.dataset.theme;
    else root.dataset.theme = theme;
    root.dataset.accent = accent;
  }
  /** Apply and remember. */
  function apply(theme, accent) {
    set(theme, accent);
    try { localStorage.setItem(KEY, JSON.stringify(current)); } catch { /* the cache is optional */ }
  }
  try {
    const saved = JSON.parse(localStorage.getItem(KEY));
    if (saved) set(saved.theme, saved.accent);
  } catch { /* first run, or storage not available */ }

  return { apply, themes: THEMES, accents: ACCENTS, get current() { return { ...current }; } };
})();
