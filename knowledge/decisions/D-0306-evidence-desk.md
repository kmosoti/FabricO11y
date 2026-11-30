# D-0306 · Shared Evidence desk renderer

On November 30, 2026, M1 adopted the Evidence desk composition for its
optional web, PWA and desktop interfaces. Results, the selected record and
its evidence stay visible together on wide displays. Narrow views preserve
selection and return focus when moving between regions. The three candidate
compositions and their tradeoffs are recorded in [D-0312](D-0312-frontend-design-direction.md).

SolidJS and strict TypeScript own the shared components. Tailwind CSS compiles
the design tokens and responsive styles into static assets. Vite builds
those assets for the browser and the native Tauri shell. The Rust reducer
continues to own bounded query transitions and snapshot identity. Browser
requests pass through the authenticated gateway. Tauri exposes typed native
commands and keeps credentials on the native side. PWA caching applies only
to the explicitly installed browser profile.

The initial toolchain target pairs SolidJS and its web renderer 2.0.4 with
the scoped Solid Vite plugin 3.0.1, Vite 8.4.0, TypeScript 7.0.2 and Tailwind
CSS and its Vite plugin 4.3.5. The desktop target uses Tauri 2.13.0 and
tauri-build 2.8.0. Lockfiles bind the versions used in each qualified build.

The existing Leptos renderer provides a baseline during the transition.
Run the same list, detail and return sequence at the same snapshot and
check cancellation, reconnect, focus and evidence availability in the
production build. Measure initial asset bytes, first authenticated query,
interaction latency and process memory on each supported platform.
Headless packages retain their existing install and startup behavior.
