/** 配置桌面开发服务器与 React 公共分包，工作区沿动态导入边界拆分。 */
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
        manualChunks(id) {
          if (id.includes("/node_modules/react/") || id.includes("/node_modules/react-dom/")) {
            return "react";
          }
          return undefined;
        },
      },
    },
  },
});
