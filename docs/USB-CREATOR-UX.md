# Malrynth USB Creator UX

The USB Creator uses native Tkinter and ttk controls with a centralized Malrynth palette. Native controls preserve keyboard traversal, focus behavior, platform text scaling and screen-reader compatibility where Tk exposes those semantics.

Tkinter does not provide a stable cross-platform API for rounded ttk element geometry or complete control of every native combobox popup element. The implementation uses restrained borders, padding, state maps, themed listbox options and a custom non-interactive Malrynth mark instead of replacing accessible controls with a custom canvas UI.

The System theme reads the Windows `AppsUseLightTheme` preference and falls back to the dark palette when the preference is unavailable. The Reduce motion control disables the indeterminate progress animation and the optional logo pulse while leaving operation state updates visible.

Physical media qualification, regular-file validation, confirmation invalidation and CLI/backend interfaces remain outside the visual layer.
