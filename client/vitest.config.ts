import vite from "./vite.config";
import { defineConfig, mergeConfig } from "vitest/config";

export default mergeConfig(
  vite,
  defineConfig({
    resolve: {
      conditions: ["browser"],
    },
    test: {
      environment: "happy-dom",
      pool: "threads",
      maxWorkers: 4,
      include: ["src/**/*.test.ts"],
    },
  }),
);
