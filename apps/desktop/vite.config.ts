/** 配置 React、Tauri 开发端口与可长期缓存的 React 运行时分包。 */
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

const source = new URL("./src", import.meta.url);
const pathname = decodeURIComponent(source.pathname);
const sourcePath = source.host ? `//${source.host}${pathname}` : pathname.replace(/^\/(?=[a-z]:\/)/i, "");

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  resolve: { alias: { "@": sourcePath } },
  server: { host: "127.0.0.1", port: 1420, strictPort: true },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    rollupOptions: {
      output: {
        manualChunks: { react: ["react", "react-dom/client", "react/jsx-runtime"] },
      },
    },
  },
});
