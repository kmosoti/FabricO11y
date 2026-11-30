import { defineConfig } from "vite";
import solid from "@solidjs/vite-plugin";
import tailwind from "@tailwindcss/vite";

export default defineConfig(({ mode }) => ({
  plugins: [
    solid(),
    tailwind(),
    {
      name: "fabric-profile",
      transformIndexHtml() {
        return [
          {
            tag: "meta",
            attrs: {
              name: "fabric-profile",
              content: mode === "desktop" ? "desktop" : "web",
            },
            injectTo: "head",
          },
        ];
      },
    },
  ],
  base: "./",
}));
