import { defineConfig } from "vite";
import site from "./vite.config";

// The site as `vite.config.ts` builds it, for `scripts/web-client-rule-e2e.ts`. The pictures of the articles are not a
// part of that test, so old pictures do not stop it.
export default defineConfig((env) => {
  const config = site(env);
  const plugins = config.plugins?.filter(
    (plugin) => !(plugin && "name" in plugin && plugin.name === "codebot-content-images"),
  );
  return { ...config, ...(plugins && { plugins }) };
});
