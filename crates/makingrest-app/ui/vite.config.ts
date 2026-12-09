import { defineConfig } from "vite";

// The app window loads the built files from ui/dist. In development Tauri points the
// window at this dev server instead.
export default defineConfig({
  clearScreen: false,
  server: { port: 5174, strictPort: true },
  build: { outDir: "dist", emptyOutDir: true, target: "es2022", chunkSizeWarningLimit: 800 },
});
